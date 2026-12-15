import { expect, onTestFinished, test, vi } from 'vitest'
import type { MigotoBridge } from '@/features/mods/migoto'
import { remoteHost } from './remote'
import { button, diagnosticId, element, game, gameDirectory, importer, localReady, mountMods, notifications, sectionTab, snapshot, t, workspaceHost } from './workspace'

const settings = '/mods?tab=settings'

test('只读加载器、部署和全局状态，重置偏好不改变任何分配或加载开关', async () => {
  // 重置写入浏览器偏好。测试结束后恢复原样，以免影响后续真实挂载。
  const key = 'ssmt4.mod-preferences.v1'
  const previous = localStorage.getItem(key)
  onTestFinished(() => {
    if (previous === null) localStorage.removeItem(key)
    else localStorage.setItem(key, previous)
  })
  const source = workspaceHost()
  const save = vi.fn<MigotoBridge['save']>()
  // 故意让全局关闭、游戏开启和包已部署同时成立，三项状态必须各自展示。
  source.modManagement.read.mockResolvedValue({ ...snapshot, enabled: false })
  source.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: true } } })
  const { root } = await mountMods({ ...source, modManagement: { ...source.modManagement, save } }, settings)
  const summary = element(root, '.game-settings')
  await vi.waitFor(() => expect(summary.textContent).toContain(t('mods.settings.globalDisabledHint')))
  expect(summary.textContent).toContain(importer.name)
  expect(summary.textContent).toContain(t('mods.sidebar.deployed'))
  expect(summary.textContent).not.toContain(t('mods.workspace.active'))
  // 跳转指向已分配管理器，概览和设置分区都不应再生成另一个开关。
  expect(summary.querySelector('input, select, [role="switch"]')).toBeNull()
  expect(root.querySelector('.modes-menu, input[id$="-global"]')).toBeNull()
  expect(element(root, '.launch-link').getAttribute('href')).toBe('/settings?section=xxmi&game=' + game.id)
  button(root, 'mods.settings.resetDefaults').click()
  const dialog = element(root, 'dialog[open]')
  expect(dialog.textContent).toContain(t('mods.settings.resetHint'))
  button(dialog, 'mods.settings.resetDefaults').click()
  await vi.waitFor(() => expect(notifications(t('mods.settings.resetDone'))).toHaveLength(1))
  // 重置只作用于页面偏好，不能改动游戏档案及全局开关。
  expect(source.gameProfiles.patch).not.toHaveBeenCalled()
  expect(source.gameProfiles.loaderCheck).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
})

test('临时档案下禁用本地偏好与重置，不能写入全局开关', async () => {
  // 恢复模式里的临时默认值不得覆盖原档案中的任何偏好。
  const source = workspaceHost()
  const save = vi.fn<MigotoBridge['save']>()
  const { root } = await mountMods({ ...source, recovery: true, modManagement: { ...source.modManagement, save } }, settings)
  const panel = element(root, '.mod-settings-panel')
  expect(panel.textContent).toContain(t('dataRecovery.temporaryProfile'))
  expect(button(panel, 'mods.settings.resetDefaults').disabled).toBe(true)
  expect(panel.querySelector('select:enabled, input:enabled')).toBeNull()
  expect(save).not.toHaveBeenCalled()
})

// 缺项、资源撤销和读取损坏对应不同恢复方式，不能统一当作默认分配。
test.each([
  { name: '无档案', value: null, hint: 'mods.workspace.unassigned' },
  { name: '只有名称', value: { info: { displayName: 'My game' } }, hint: 'mods.workspace.unassigned' },
  { name: '缺少模式', value: { launch: { migotoEnabled: true } }, hint: 'mods.workspace.unassigned' },
  { name: '能力已撤下', value: { launch: { migotoMode: 'dx12', migotoEnabled: true } }, hint: 'mods.workspace.unavailable' },
  { name: '档案无效', value: { launch: { migotoMode: 2 } }, hint: 'game.profile.readFailed' },
])('$name 时不读取默认库或接受导入和下载，保留前往当前游戏设置的入口', async ({ value, hint }) => {
  const host = remoteHost()
  host.gameProfiles.read.mockResolvedValue({ value })
  // 特意带上历史链接中的有效模式，验证只有游戏 ID 能影响选择。
  const { root } = await mountMods(host, '/mods?game=arcade&mode=dx11&workspace=dx11')
  await vi.waitFor(() => expect(element(root, '.local-mods').textContent).toContain(t(hint)))
  expect(element(root, '.sidebar-shortcut').getAttribute('href')).toBe('/settings?section=mod-management&game=' + game.id)
  expect(root.textContent).not.toContain(gameDirectory)
  expect(button(root, 'mods.local.importMod').disabled).toBe(true)
  expect(button(root, 'mods.local.openModsFolder').disabled).toBe(true)
  // 下载分区可以浏览，但没有安装目标就不应解析文件或创建任务。
  sectionTab(root, 'remote').click()
  await vi.waitFor(() => expect(button(root, 'mods.remote.chooseFile').disabled).toBe(true))
  expect(element(root, '.remote-mods').textContent).toContain(t(hint))
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(element(root, '.game-settings').textContent).toContain(t(hint)))
  expect(host.modManagement.mods).not.toHaveBeenCalled()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
  expect(host.remoteMods.details).not.toHaveBeenCalled()
})

test('刷新时档案读取失败撤回上次目录，成功后重新读取并恢复操作', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  expect(element(root, '.sidebar-path').textContent).toContain('/Mod/DX11/Mods')
  // 刷新前的成功清单不会计入失败后的重试次数。
  host.modManagement.mods.mockClear()
  host.gameProfiles.read.mockResolvedValue({ error: 'offline', operationId: diagnosticId })
  const refresh = button(element(root, '.overview-card'), 'mods.actions.refresh')
  refresh.click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('game.profile.readFailed')))
  expect(notifications(diagnosticId)).toHaveLength(1)
  expect(button(panel, 'mods.local.importMod').disabled).toBe(true)
  expect(root.querySelector('.sidebar-path')).toBeNull()
  expect(host.modManagement.mods).not.toHaveBeenCalled()
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: false } } })
  refresh.click()
  await localReady(root)
  expect(host.modManagement.mods).toHaveBeenCalledOnce()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('点入导入后复核分配，若另一窗口已改派则阻止旧操作并展示新库', async () => {
  const host = workspaceHost()
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, capabilities: [
    ...(importer.capabilities ?? []), { mode: 'wwmi-dx12', workspace: 'dx12', dependencies: [] },
  ] }] })
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  // 关闭加载功能不会清空明确分配的目录，刷新后仍然可以查看库。
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12', migotoEnabled: false } } })
  button(panel, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(notifications(t('mods.workspace.assignmentChanged'))).toHaveLength(1))
  await localReady(root)
  expect(element(root, '.sidebar-path').textContent).toContain('/Mod/DX12/Mods')
  // 页面会重新读取新库，但用户还没有为新库确认过任何导入。
  expect(host.modManagement.mods.mock.calls.every(call => call[2].kind === 'list')).toBe(true)
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('本地写入前档案读取失败，保留错误提示且不复用旧选择', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  host.gameProfiles.read.mockResolvedValue({ error: 'offline', operationId: diagnosticId })
  // 复核失败应先拦住文件选择器，避免拿到本不应导入的压缩包。
  button(panel, 'mods.local.importArchive').click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('game.profile.readFailed')))
  expect(notifications(diagnosticId)).toHaveLength(1)
  expect(host.modManagement.mods.mock.calls.every(call => call[2].kind === 'list')).toBe(true)
  expect(button(panel, 'mods.local.importArchive').disabled).toBe(true)
})

test('读盘期间窗口多次回到前台，回执到达后只重查一次分配', async () => {
  const host = workspaceHost()
  const pending = Promise.withResolvers<[]>()
  host.modManagement.mods.mockReturnValueOnce(pending.promise)
  const { root } = await mountMods(host)
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenCalledOnce())
  // 上一个工作区的列表还没到达，另一窗口已移除该游戏的加载器。
  host.modManagement.read.mockClear()
  host.gameProfiles.read.mockResolvedValue({ value: null })
  window.dispatchEvent(new Event('focus'))
  window.dispatchEvent(new Event('focus'))
  expect(host.modManagement.read).not.toHaveBeenCalled()
  // 旧清单返回后没有分配，不能再向上一次解析到的目录发起第二次扫描。
  pending.resolve([])
  await vi.waitFor(() => expect(root.textContent).toContain(t('mods.workspace.unassigned')))
  expect(host.modManagement.read).toHaveBeenCalledOnce()
  expect(host.modManagement.mods).toHaveBeenCalledOnce()
  expect(button(root, 'mods.local.openModsFolder').disabled).toBe(true)
})
