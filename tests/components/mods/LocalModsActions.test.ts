import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { LocalModEntry } from '../../../src/features/mods/model'
import {
  atlas, button, diagnosticId, element, game, gameDirectory, localMods, localReady, localRow,
  localRows, loose, mountMods, notifications, t, taskId, workspaceHost, zebra,
} from './workspace'

test('批量禁用可取消；失败重扫真实目录；卸载必须二次确认', async () => {
  const host = workspaceHost()
  // 两项都已启用，宿主可以只移动前一项后在第二项出错。
  const enabledAtlas = { ...atlas, enabled: true, relativePath: 'Mod/Atlas' }
  host.migoto.mods.mockResolvedValueOnce([zebra, enabledAtlas, loose])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  for (const item of [zebra, atlas]) element<HTMLInputElement>(localRow(panel, item.name), 'input').click()
  await nextTick()
  const disable = button(panel, 'mods.local.disableSelected')
  host.migoto.mods.mockClear()
  disable.click()
  await nextTick()
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain(t('mods.local.disableConfirm', { count: 2 }))
  // 原生取消只关闭弹窗，不能把草稿动作分派到宿主。
  button(dialog, 'game.common.cancel').click()
  expect(dialog.open).toBe(false)
  expect(host.migoto.mods).not.toHaveBeenCalled()

  // 刷新不能抹掉原始失败或回滚磁盘已完成的操作。
  host.migoto.mods.mockResolvedValueOnce({ error: '部分条目移动失败', operationId: diagnosticId })
    .mockResolvedValueOnce([{ ...zebra, enabled: false, relativePath: '.Mod/Zebra' }, enabledAtlas, loose])
  disable.click()
  await nextTick()
  button(dialog, 'mods.local.confirm').click()
  await vi.waitFor(() => expect(localRow(panel, zebra.name).textContent).toContain('.Mod/Zebra'))
  expect(host.migoto.mods).toHaveBeenNthCalledWith(1, game.id, taskId, { kind: 'change', action: 'disable', ids: [zebra.id, atlas.id] })
  expect(host.migoto.mods).toHaveBeenNthCalledWith(2, game.id, taskId, { kind: 'list' })
  expect(notifications(`部分条目移动失败 [诊断 ${diagnosticId}]`)).toHaveLength(1)
  expect(root.querySelector('[role="alert"]')).toBeNull()

  // 重新扫描保留仍存在的选择，删除横跨启用和禁用目录。
  const uninstall = button(panel, 'mods.local.uninstallSelected')
  uninstall.click()
  await nextTick()
  expect(dialog.textContent).toContain(t('mods.local.uninstallConfirm', { count: 2 }))
  expect([...dialog.querySelectorAll('li strong')].map(name => name.textContent)).toEqual([zebra.name, atlas.name])
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual(['.Mod/Zebra', enabledAtlas.relativePath])
  // 草稿不能跟着背景行的选择变化，确认后仍提交原来列出的两项。
  const checked = element<HTMLInputElement>(localRow(panel, atlas.name), 'input')
  checked.checked = false
  checked.dispatchEvent(new Event('change'))
  await nextTick()
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual(['.Mod/Zebra', enabledAtlas.relativePath])
  expect(host.migoto.mods).toHaveBeenCalledTimes(2)
  host.migoto.mods.mockResolvedValueOnce([loose])
  button(dialog, 'mods.local.confirm').click()
  expect(host.migoto.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'uninstall', ids: [zebra.id, atlas.id] })
  // 检查行已移除，而不只看按钮因提交中暂时禁用。
  await vi.waitFor(() => expect(localRows(panel)).toEqual([loose.name]))
  expect(uninstall.disabled).toBe(true)
  expect(root.querySelector('[role="alert"]')).toBeNull()
})

test('同名附件可不勾选单独卸载，取消不触盘且另一附件保留', async () => {
  const host = workspaceHost()
  // 同一发布页面的两个附件可以共用名称，路径与 ID 仍各自独立。
  const selected = { ...zebra, id: 'package:gb-42-101', name: 'Shared Outfit', relativePath: 'Mod/gb-42-101' }
  const sibling = { ...atlas, id: 'package:gb-42-102', name: selected.name, relativePath: '.Mod/gb-42-102' }
  host.migoto.mods.mockResolvedValueOnce([selected, sibling, loose])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  const row = [...panel.querySelectorAll('.mod-row')].find(item => item.querySelector('.mod-path')?.textContent === selected.relativePath)!
  const uninstall = button(row, 'mods.local.actionUninstall')
  expect(localRows(panel).filter(name => name === selected.name)).toHaveLength(2)
  expect(button(panel, 'mods.local.uninstallSelected').disabled).toBe(true)
  host.migoto.mods.mockClear()
  uninstall.click()
  await nextTick()
  expect(dialog.open).toBe(true)
  expect(element(dialog, 'li strong').textContent).toBe(selected.name)
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual([selected.relativePath])
  button(dialog, 'game.common.cancel').click()
  expect(dialog.open).toBe(false)
  expect(host.migoto.mods).not.toHaveBeenCalled()

  host.migoto.mods.mockResolvedValueOnce([sibling, loose])
  uninstall.click()
  await nextTick()
  button(dialog, 'mods.local.confirm').click()
  expect(host.migoto.mods).toHaveBeenCalledExactlyOnceWith(game.id, taskId, {
    kind: 'change', action: 'uninstall', ids: [selected.id],
  })
  await localReady(root)
  expect(element(localRow(panel, sibling.name), '.mod-path').textContent).toBe(sibling.relativePath)
  expect(localRows(panel).filter(name => name === sibling.name)).toHaveLength(1)
})

test('文件夹、压缩包导入与路径打开由宿主管理；打开失败只发公共通知', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  // 根目录请求不带条目标识；打开某项则不把页面中展示的绝对路径交给宿主。
  button(panel, 'mods.local.openModsFolder').click()
  expect(host.migoto.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, undefined)
  host.migoto.openModFolder.mockResolvedValueOnce({ error: '目录不可访问', operationId: diagnosticId })
  const openAtlas = button(localRow(panel, atlas.name), 'mods.local.actionOpenFolder')
  expect(openAtlas.title).toContain(gameDirectory + '/.Mod/Atlas')
  openAtlas.click()
  await vi.waitFor(() => expect(notifications('目录不可访问')).toHaveLength(1))
  expect(host.migoto.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, atlas.id)
  // 散装 INI 不可管理，但宿主仍能按它的 ID 打开父目录。
  const openLoose = button(localRow(panel, loose.name), 'mods.local.actionOpenFolder')
  expect(openLoose.title).toBe(`${t('mods.local.actionOpenFolder')} · ${gameDirectory}/Mod`)
  openLoose.click()
  expect(host.migoto.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, loose.id)
  // 刷新不会重新发送上一次打开目录的错误。
  button(panel, 'mods.actions.refresh').click()
  await localReady(root)
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(notifications('目录不可访问')).toHaveLength(1)

  // 文件夹导入沿用启用偏好，压缩包由宿主保留为禁用。
  button(panel, 'mods.local.importMod').click()
  expect(host.migoto.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import', enabled: true })
  await localReady(root)
  const pending = Promise.withResolvers<LocalModEntry[]>()
  host.migoto.mods.mockReturnValueOnce(pending.promise)
  const archive = button(panel, 'mods.local.importArchive')
  archive.click()
  await nextTick()
  expect(archive.disabled).toBe(true)
  // 故意再次点击待处理命令，防止重复打开系统文件选择器。
  archive.click()
  expect(host.migoto.mods.mock.calls.filter(([, , operation]) => operation.kind === 'import-archive')).toHaveLength(1)
  expect(host.migoto.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import-archive' })
  // 回执带来的新条目要出现在列表，而非仅退出忙碌状态。
  pending.resolve([...localMods, { id: 'fox', name: 'Fox Skin', relativePath: '.Mod/Fox', enabled: false }])
  await localReady(root)
  expect(localRow(panel, 'Fox Skin').textContent).toContain('.Mod/Fox')
})
