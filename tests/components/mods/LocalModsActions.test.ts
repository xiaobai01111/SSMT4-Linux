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
  const enabledAtlas = { ...atlas, enabled: true, relativePath: 'Mod/DX11/Mods/Atlas' }
  host.modManagement.mods.mockResolvedValueOnce([zebra, enabledAtlas, loose])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  for (const item of [zebra, atlas]) element<HTMLInputElement>(localRow(panel, item.name), 'input').click()
  await nextTick()
  const disable = button(panel, 'mods.local.disableSelected')
  host.modManagement.mods.mockClear()
  disable.click()
  await nextTick()
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain(t('mods.local.disableConfirm', { count: 2 }))
  // 原生取消只关闭弹窗，不能把草稿动作分派到宿主。
  button(dialog, 'game.common.cancel').click()
  expect(dialog.open).toBe(false)
  expect(host.modManagement.mods).not.toHaveBeenCalled()

  // 刷新不能抹掉原始失败或回滚磁盘已完成的操作。
  host.modManagement.mods.mockResolvedValueOnce({ error: '部分条目移动失败', operationId: diagnosticId })
    .mockResolvedValueOnce([{ ...zebra, enabled: false, relativePath: 'Mod/DX11/Mods/.Mods/Zebra.disable' }, enabledAtlas, loose])
  disable.click()
  await nextTick()
  button(dialog, 'mods.local.confirm').click()
  await vi.waitFor(() => expect(localRow(panel, zebra.name).textContent).toContain('Mod/DX11/Mods/.Mods/Zebra.disable'))
  expect(host.modManagement.mods).toHaveBeenNthCalledWith(1, game.id, taskId, { kind: 'change', action: 'disable', ids: [zebra.id, atlas.id] }, 'dx11')
  expect(host.modManagement.mods).toHaveBeenNthCalledWith(2, game.id, taskId, { kind: 'list' }, 'dx11')
  expect(notifications(`部分条目移动失败 [诊断 ${diagnosticId}]`)).toHaveLength(1)
  expect(root.querySelector('[role="alert"]')).toBeNull()

  // 重新扫描保留仍存在的选择，删除横跨启用和禁用目录。
  const uninstall = button(panel, 'mods.local.uninstallSelected')
  uninstall.click()
  await nextTick()
  expect(dialog.textContent).toContain(t('mods.local.uninstallConfirm', { count: 2 }))
  expect([...dialog.querySelectorAll('li strong')].map(name => name.textContent)).toEqual([zebra.name, atlas.name])
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual(['Mod/DX11/Mods/.Mods/Zebra.disable', enabledAtlas.relativePath])
  // 草稿不能跟着背景行的选择变化，确认后仍提交原来列出的两项。
  const checked = element<HTMLInputElement>(localRow(panel, atlas.name), 'input')
  checked.checked = false
  checked.dispatchEvent(new Event('change'))
  await nextTick()
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual(['Mod/DX11/Mods/.Mods/Zebra.disable', enabledAtlas.relativePath])
  expect(host.modManagement.mods).toHaveBeenCalledTimes(2)
  host.modManagement.mods.mockResolvedValueOnce([loose])
  button(dialog, 'mods.local.confirm').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'uninstall', ids: [zebra.id, atlas.id] }, 'dx11'))
  // 检查行已移除，而不只看按钮因提交中暂时禁用。
  await vi.waitFor(() => expect(localRows(panel)).toEqual([loose.name]))
  expect(uninstall.disabled).toBe(true)
  expect(root.querySelector('[role="alert"]')).toBeNull()
})

test('同名附件可不勾选单独卸载，取消不触盘且另一附件保留', async () => {
  const host = workspaceHost()
  // 同一发布页面的两个附件可以共用名称，路径与 ID 仍各自独立。
  const selected = { ...zebra, id: 'package:gb-42-101', name: 'Shared Outfit', relativePath: 'Mod/DX11/Mods/gb-42-101' }
  const sibling = { ...atlas, id: 'package:gb-42-102', name: selected.name, relativePath: 'Mod/DX11/Mods/.Mods/gb-42-102.disable' }
  host.modManagement.mods.mockResolvedValueOnce([selected, sibling, loose])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  const row = [...panel.querySelectorAll('.mod-row')].find(item => item.querySelector('.mod-path')?.textContent === selected.relativePath)!
  const uninstall = button(row, 'mods.local.actionUninstall')
  expect(localRows(panel).filter(name => name === selected.name)).toHaveLength(2)
  expect(button(panel, 'mods.local.uninstallSelected').disabled).toBe(true)
  host.modManagement.mods.mockClear()
  uninstall.click()
  await nextTick()
  expect(dialog.open).toBe(true)
  expect(element(dialog, 'li strong').textContent).toBe(selected.name)
  expect([...dialog.querySelectorAll('li code')].map(path => path.textContent)).toEqual([selected.relativePath])
  button(dialog, 'game.common.cancel').click()
  expect(dialog.open).toBe(false)
  expect(host.modManagement.mods).not.toHaveBeenCalled()

  host.modManagement.mods.mockResolvedValueOnce([sibling, loose])
  uninstall.click()
  await nextTick()
  button(dialog, 'mods.local.confirm').click()
  await localReady(root)
  expect(host.modManagement.mods).toHaveBeenCalledExactlyOnceWith(game.id, taskId, {
    kind: 'change', action: 'uninstall', ids: [selected.id],
  }, 'dx11')
  expect(element(localRow(panel, sibling.name), '.mod-path').textContent).toBe(sibling.relativePath)
  expect(localRows(panel).filter(name => name === sibling.name)).toHaveLength(1)
})

test('文件夹、压缩包导入与路径打开由宿主管理；打开失败只发公共通知', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  // 根目录请求不带条目标识；打开某项则不把页面中展示的绝对路径交给宿主。
  button(panel, 'mods.local.openModsFolder').click()
  await vi.waitFor(() => expect(host.modManagement.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, undefined, 'dx11'))
  host.modManagement.openModFolder.mockResolvedValueOnce({ error: '目录不可访问', operationId: diagnosticId })
  const openAtlas = button(localRow(panel, atlas.name), 'mods.local.actionOpenFolder')
  expect(openAtlas.title).toContain(gameDirectory + '/Mod/DX11/Mods/.Mods/Atlas.disable')
  openAtlas.click()
  await vi.waitFor(() => expect(notifications('目录不可访问')).toHaveLength(1))
  expect(host.modManagement.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, atlas.id, 'dx11')
  // 散装 INI 不可管理，但宿主仍能按它的 ID 打开父目录。
  const openLoose = button(localRow(panel, loose.name), 'mods.local.actionOpenFolder')
  expect(openLoose.title).toBe(`${t('mods.local.actionOpenFolder')} · ${gameDirectory}/Mod/DX11/Mods`)
  openLoose.click()
  await vi.waitFor(() => expect(host.modManagement.openModFolder).toHaveBeenLastCalledWith(game.id, taskId, loose.id, 'dx11'))
  // 刷新不会重新发送上一次打开目录的错误。
  button(panel, 'mods.actions.refresh').click()
  await localReady(root)
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(notifications('目录不可访问')).toHaveLength(1)

  // 页面只传导入意图，是否启用由宿主在选定路径后决定。
  button(panel, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import' }, 'dx11'))
  await localReady(root)
  const pending = Promise.withResolvers<LocalModEntry[]>()
  host.modManagement.mods.mockReturnValueOnce(pending.promise)
  const archive = button(panel, 'mods.local.importArchive')
  archive.click()
  await nextTick()
  expect(archive.disabled).toBe(true)
  // 故意再次点击待处理命令，防止重复打开系统文件选择器。
  archive.click()
  await vi.waitFor(() => expect(host.modManagement.mods.mock.calls.filter(([, , operation]) => operation.kind === 'import-archive')).toHaveLength(1))
  expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import-archive' }, 'dx11')
  // 回执带来的新条目要出现在列表，而非仅退出忙碌状态。
  pending.resolve([...localMods, { id: 'fox', name: 'Fox Skin', relativePath: 'Mod/DX11/Mods/.Mods/Fox.disable', enabled: false }])
  await localReady(root)
  expect(localRow(panel, 'Fox Skin').textContent).toContain('Mod/DX11/Mods/.Mods/Fox.disable')
})

test('游戏本体冲突不是空列表；拒绝打开和导入时保留本次诊断', async () => {
  const host = workspaceHost()
  // 宿主给每种操作分配自己的诊断号，不能用扫描失败代替打开或导入失败。
  const conflict = { error: '原生拒绝', errorCode: 'MOD_WORKSPACE_BODY_CONFLICT', operationId: diagnosticId }
  host.modManagement.mods.mockResolvedValue(conflict)
  host.modManagement.openModFolder.mockResolvedValue({ ...conflict, operationId: 'cafe-1-3' })
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const explanation = t('migoto.workspace.bodyConflict')
  // 扫描无权读取时统计是未知，不得将未读取伪装为两个目录均为空。
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.local.unavailable')))
  expect(panel.textContent).not.toContain(t('mods.local.emptyTitle'))
  expect(panel.textContent).not.toContain(t('mods.local.emptyHint'))
  expect(root.querySelector('.overview-stats [data-tone="loaded"] dd')?.textContent).toBe(t('migoto.check.status.unknown'))
  expect(root.querySelector('.overview-stats [data-tone="disabled"] dd')?.textContent).toBe(t('migoto.check.status.unknown'))
  expect(root.querySelector('.sidebar-path')).toBeNull()
  expect(panel.querySelector('.segmented-group small')).toBeNull()
  expect(notifications(`${explanation} [诊断 ${diagnosticId}]`)).not.toHaveLength(0)

  button(panel, 'mods.local.openModsFolder').click()
  await vi.waitFor(() => expect(notifications(`${explanation} [诊断 cafe-1-3]`)).toHaveLength(1))
  expect(host.modManagement.openModFolder).toHaveBeenCalledExactlyOnceWith(game.id, taskId, undefined, 'dx11')
  host.modManagement.mods.mockClear().mockResolvedValueOnce({ ...conflict, operationId: 'cafe-1-4' })
  button(panel, 'mods.local.importArchive').click()
  await vi.waitFor(() => expect(notifications(`${explanation} [诊断 cafe-1-4]`)).toHaveLength(1))
  await localReady(root)
  expect(host.modManagement.mods).toHaveBeenCalledExactlyOnceWith(game.id, taskId, { kind: 'import-archive' }, 'dx11')
  expect(localRows(panel)).toEqual([])
})
