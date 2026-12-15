import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { button, element, game, gameDirectory, localReady, localRows, mountMods, sectionTab, t, taskId, workspaceHost } from './workspace'

test('无桌面桥时只能操作预览条目，且退出后不保留预览修改', async () => {
  const { root } = await mountMods()
  const panel = element(root, '.local-mods')
  // 没有游戏目录又没有桌面宿主，真实操作与示例入口必须区分。
  expect(element<HTMLButtonElement>(root, '.mods__sidebar header button').disabled).toBe(true)
  expect(element(root, '.overview-card').textContent).toContain(t('mods.sidebar.noGame'))
  expect(panel.textContent).toContain(t('mods.desktopOnly'))
  expect(button(panel, 'mods.local.importMod').disabled).toBe(true)
  expect(button(panel, 'mods.local.openModsFolder').disabled).toBe(true)
  button(element(panel, '[role="status"]'), 'mods.local.previewStart').click()
  await nextTick()
  expect(panel.textContent).toContain(t('mods.local.previewNotice'))
  const hud = 'Mod Clean HUD Preset'
  const control = element<HTMLInputElement>(panel, `input[aria-label="${hud}"]`)
  const row = control.closest('li')!
  // 预览移到 Mods/.Mods 后依然要保留原条目的选择控件。
  element<HTMLButtonElement>(row, '[role=switch]').click()
  await nextTick()
  expect(row.textContent).toContain('Mod/DX11/Mods/.Mods/CleanHUD.disable')
  // 预览不能打开样例目录，也不能假装向桌面端发送请求。
  expect(button(row, 'mods.local.actionOpenFolder').disabled).toBe(true)
  expect(button(panel, 'mods.local.openModsFolder').disabled).toBe(true)
  expect(panel.textContent).not.toContain('/home/user')
  element<HTMLButtonElement>(row, '[role=switch]').click()
  await nextTick()
  expect(row.textContent).toContain('Mod/DX11/Mods/CleanHUD')
  expect(row.textContent).not.toContain('Mod/DX11/Mods/.Mods/CleanHUD.disable')

  // 删除只影响本次预览，既不修改统计，也不会成为下次预览的数据来源。
  button(row, 'mods.local.actionUninstall').click()
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  expect(dialog.open).toBe(true)
  await nextTick()
  expect(element(dialog, 'li code').textContent).toBe('Mod/DX11/Mods/CleanHUD')
  button(dialog, 'mods.local.confirm').click()
  await nextTick()
  expect(localRows(panel)).not.toContain(hud)
  expect(element(root, '[data-tone="loaded"] .stat-value').textContent).toBe('0')
  // 退出后重新进入，再从原有示例生成列表。
  button(panel, 'mods.local.previewExit').click()
  await nextTick()
  expect(localRows(panel)).toEqual([])
  expect(panel.textContent).not.toContain('/home/user')
  button(element(panel, '[role="status"]'), 'mods.local.previewStart').click()
  await nextTick()
  expect(localRows(panel)).toContain(hud)
})

test('已安装游戏的预览行不能打开真实文件管理器，根目录仍可打开', async () => {
  const host = workspaceHost()
  // 已安装且目录为空也可预览，不能把这种情况等同于没有桌面桥。
  host.modManagement.mods.mockResolvedValue([])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  expect([...panel.querySelectorAll('.path-tile code')].map(code => code.textContent))
    .toEqual([gameDirectory + '/Mod/DX11/Mods', gameDirectory + '/Mod/DX11/Mods/.Mods', gameDirectory + '/Mod/DX11/ShaderFixes'])
  button(panel, 'mods.local.previewStart').click()
  await nextTick()
  const row = element(panel, '.mod-row')
  const openSample = button(row, 'mods.local.actionOpenFolder')
  expect(openSample.disabled).toBe(true)
  openSample.click()
  expect(host.modManagement.openModFolder).not.toHaveBeenCalled()
  // 根按钮仍指向当前安装的真实目录，样例行不能借用这个入口。
  button(panel, 'mods.local.openModsFolder').click()
  await vi.waitFor(() => expect(host.modManagement.openModFolder).toHaveBeenCalledExactlyOnceWith(game.id, taskId, undefined, 'dx11'))
})

test('没有游戏时不显示游戏开关，远程刷新不可用', async () => {
  // 同一无宿主环境仍允许进入其他分区查看使用条件。
  const { root } = await mountMods(undefined, '/mods?tab=settings')
  expect(element(root, '.mod-settings-panel').textContent).toContain(t('mods.settings.noGameSelected'))
  expect(root.querySelector('.game-settings input')).toBeNull()
  sectionTab(root, 'remote').click()
  await vi.waitFor(() => expect(root.querySelector('.remote-mods')).not.toBeNull())
  const panel = element(root, '.remote-mods')
  expect(panel.textContent).toContain(t('mods.desktopOnly'))
  expect(button(panel, 'mods.actions.refresh').disabled).toBe(true)
})

test('桌面资源库无游戏时显示引导，不接受刷新与导入操作', async () => {
  // 空资源库不等同于网页预览，已连接宿主时使用资源库提示。
  const host = workspaceHost()
  host.gameResources.list.mockResolvedValue([])
  const { root } = await mountMods(host)
  const panel = element(root, '.local-mods')
  expect(panel.textContent).toContain(t('mods.local.noGames'))
  expect(button(panel, 'mods.actions.refresh').disabled).toBe(true)
  expect(button(panel, 'mods.local.importMod').disabled).toBe(true)
  expect(button(panel, 'mods.local.openModsFolder').disabled).toBe(true)
  expect(host.modManagement.mods).not.toHaveBeenCalled()
})
