import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { atlas, button, element, game, gameDirectory, localReady, localRows, loose, mountMods, notifications, sectionTab, select, t, taskId, workspaceHost, zebra } from './workspace'

const path = '/mods?tab=settings'
const preferenceKey = 'ssmt4.mod-preferences.v1'

test('读取已保存的偏好；修改列表显示、导入行为与批量确认，随后恢复默认值', async () => {
  // 预置旧设置验证挂载后的真正读取；退出后不把存储留给下一条用例。
  const previous = localStorage.getItem(preferenceKey)
  onTestFinished(() => {
    if (previous === null) localStorage.removeItem(preferenceKey)
    else localStorage.setItem(preferenceKey, previous)
  })
  const savedPreferences = JSON.stringify({ defaultFilter: 'enabled' })
  localStorage.setItem(preferenceKey, savedPreferences)
  const host = workspaceHost()
  const { root } = await mountMods(host, path)
  let panel = element(root, '.mod-settings-panel')
  await nextTick()
  const filter = element<HTMLSelectElement>(panel, 'select[id$="-default-filter"]')
  expect(filter.value).toBe('enabled')
  // 过滤与排序是独立偏好，切回列表时两项都必须生效。
  await select(filter, 'disabled')
  await select(element<HTMLSelectElement>(panel, 'select[id$="-local-sort"]'), 'name')
  // 三项是独立的列表行为，不能因更新其中一项而覆盖其他设置。
  for (const key of ['showModDetails', 'autoEnableOnImport', 'confirmBatchDisable']) {
    const control = element<HTMLInputElement>(panel, `input[id$="-${key}"]`)
    expect(control.checked).toBe(true)
    control.click()
    await nextTick()
    expect(control.checked).toBe(false)
  }
  // 等最后一笔实际落盘；Vue 的刷新不会等待逐笔排队的保存。
  await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(preferenceKey)!)).toMatchObject({
    defaultFilter: 'disabled', localSort: 'name', showModDetails: false,
    autoEnableOnImport: false, confirmBatchDisable: false,
  }))

  // 从设置切回真实列表，确认不是仅更新了表单当前的显示值。
  sectionTab(root, 'local').click()
  await vi.waitFor(() => expect(root.querySelector('.local-mods')).not.toBeNull())
  const local = await localReady(root)
  expect(localRows(local)).toEqual([atlas.name])
  button(local, 'mods.local.filter.all').click()
  // 清除过滤后才能区分按名称和按状态排序。
  await nextTick()
  expect(localRows(local)).toEqual([atlas.name, loose.name, zebra.name])
  expect(local.textContent).not.toContain(zebra.author)
  button(local, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import' }, 'dx11'))
  await localReady(root)
  // 配置关闭的是批量禁用确认，不是危险的卸载确认。
  element<HTMLInputElement>(local, `input[aria-label="${zebra.name}"]`).click()
  await nextTick()
  button(local, 'mods.local.disableSelected').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'disable', ids: [zebra.id] }, 'dx11'))
  expect(element<HTMLDialogElement>(root, 'dialog').open).toBe(false)

  // 改动跨分区保留；恢复默认只发一条通知，不在面板留成功提示。
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(root.querySelector('.mod-settings-panel')).not.toBeNull())
  panel = element(root, '.mod-settings-panel')
  button(panel, 'mods.settings.resetDefaults').click()
  const reset = element<HTMLDialogElement>(panel, 'dialog[open]')
  expect(reset.textContent).toContain(t('mods.settings.resetHint'))
  button(reset, 'mods.settings.resetDefaults').click()
  await vi.waitFor(() => expect(notifications(t('mods.settings.resetDone'))).toHaveLength(1))
  // 不通过偏好读取器检查默认值，否则缺失或损坏的存储也会被默认值掩盖。
  const defaults = JSON.parse(localStorage.getItem(preferenceKey)!)
  expect(defaults).toMatchObject({
    defaultFilter: 'all', localSort: 'status', showModDetails: true,
    autoEnableOnImport: true, confirmBatchDisable: true,
  })
  // 恢复后再次编辑，确认重置没有中断后续写入或重复通知。
  await select(element<HTMLSelectElement>(panel, 'select[id$="-default-filter"]'), 'enabled')
  await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(preferenceKey)!)).toMatchObject({ defaultFilter: 'enabled' }))
  expect(panel.querySelector('[role="status"]')).toBeNull()
  expect(notifications(t('mods.settings.resetDone'))).toHaveLength(1)
})

test('设置显示受管目录，下载与导入器管理跳转到不同设置分区', async () => {
  const { root, router } = await mountMods(workspaceHost(), path)
  const panel = element(root, '.mod-settings-panel')
  // 安装任务提供两个不同的真实目录，不能在界面固定成同一路径。
  await vi.waitFor(() => expect(panel.textContent).toContain(gameDirectory + '/Mod/DX11/ShaderFixes'))
  expect([...panel.querySelectorAll('code')].map(code => code.textContent)).toEqual([
    gameDirectory + '/Mod/DX11/Mods', gameDirectory + '/Mod/DX11/ShaderFixes',
  ])
  // 两个链接都走真实路由；不是窗口直接打开设置首页。
  const downloads = element<HTMLAnchorElement>(panel, 'a[href="/settings?section=download-config"]')
  const manager = element<HTMLAnchorElement>(panel, 'a[href="/settings?section=xxmi&game=' + game.id + '"]')
  downloads.click()
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/settings?section=download-config'))
  manager.click()
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/settings?section=xxmi&game=' + game.id))
})
