import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { GameResource } from '../../../src/desktop/bridge'
import {
  button, diagnosticId, element, enter, game, gameDirectory, importer, localReady, localRow, localRows,
  mountMods, notifications, otherGame, sectionTab, chooseGame, snapshot, t, taskId, workspaceHost, zebra,
} from './workspace'

const savedCover = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'
const catalogCover = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aKgAAAABJRU5ErkJggg=='

test('总览使用个人封面与游戏名称，错误的封面回退到目录图像', async () => {
  const host = workspaceHost()
  // 个人封面和资源底图必须共存，才能验证出错后的候选顺序。
  host.gameResources.artwork.mockImplementation(async (_game, role) => role === 'background' ? catalogCover : null)
  host.gameProfiles.read.mockImplementation(async id => ({ value: id === game.id ? {
    info: { displayName: 'Custom Arcade', cover: savedCover }, launch: { migotoEnabled: true, migotoMode: 'dx11' },
  } : null }))
  const { root } = await mountMods(host)
  const overview = element(root, '.overview-card')
  await vi.waitFor(() => expect(overview.querySelector('.overview-cover')?.getAttribute('src')).toBe(savedCover))
  await localReady(root)
  expect(overview.textContent).toContain('Custom Arcade')
  expect(overview.textContent).toContain(importer.name)
  expect(overview.textContent).toContain('#' + importer.taskId)
  expect(overview.textContent).toContain(t('migoto.global.enabled'))
  // 顶部总览同时依赖游戏清单、已保存配置和磁盘扫描结果。
  expect([...overview.querySelectorAll('.stat-value')].map(node => node.textContent)).toEqual(['2', '1', '1', '2'])
  expect(overview.textContent).toContain(t('mods.overview.totalGamesDesc', { pinned: 1 }))
  expect(overview.textContent).toContain(t('mods.sidebar.deployed'))
  expect(element(root, '.sidebar-context').textContent).toContain(gameDirectory + '/Mod/DX11/Mods')

  // 封面失败应丢弃当前候选，而非移除游戏或改变目录中的状态。
  element<HTMLImageElement>(overview, '.overview-cover').dispatchEvent(new Event('error'))
  await vi.waitFor(() => expect(overview.querySelector('.overview-cover')?.getAttribute('src')).toBe(catalogCover))
  expect(host.gameResources.artwork).toHaveBeenCalledWith(game.id, 'background')
})

test('分区与游戏深链接保留无关查询参数，切换后清除旧游戏的搜索和选择', async () => {
  const host = workspaceHost()
  const { root, router } = await mountMods(host, '/mods?game=arcade&tab=invalid&from=home')
  const local = await localReady(root)
  // 非法分区仍能落到本地，而不是丢掉游戏和来源两个查询参数。
  expect(document.title).toBe(t('mods.pageTitle', { section: t('mods.nav.local') }))
  expect(sectionTab(root, 'local').getAttribute('aria-current')).toBe('page')
  const search = element<HTMLInputElement>(local, 'input[type="search"]')
  await enter(search, 'zebra')
  expect(localRows(local)).toEqual([zebra.name])
  element<HTMLInputElement>(local, `input[aria-label="${zebra.name}"]`).click()
  await nextTick()
  expect(button(local, 'mods.local.disableSelected').disabled).toBe(false)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  button(local, 'mods.local.uninstallSelected').click()
  expect(dialog.open).toBe(true)
  // URL 指定游戏时，侧栏需更新深链接并清理组件的旧选择。
  await chooseGame(root, otherGame.id)
  await vi.waitFor(() => expect(router.currentRoute.value.query.game).toBe(otherGame.id))
  expect(search.value).toBe('')
  expect(button(local, 'mods.local.disableSelected').disabled).toBe(true)
  expect(dialog.open).toBe(false)
  // 切换后尝试触发旧确认，不能把旧游戏的动作转交给新游戏。
  button(dialog, 'mods.local.confirm').click()
  expect(host.modManagement.mods.mock.calls.every(([, , operation]) => operation.kind === 'list')).toBe(true)
  expect(local.textContent).toContain(t('mods.local.noImporter', { game: otherGame.name }))
  expect(element(root, '.overview-card').textContent).toContain(t('mods.sidebar.noImporter'))
  expect(element<HTMLAnchorElement>(local, 'a').getAttribute('href')).toBe('/settings?section=mod-management&game=' + otherGame.id)

  // 切分区时继续沿用同一款无导入器的游戏。
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ game: otherGame.id, tab: 'settings', from: 'home' }))
  expect(sectionTab(root, 'settings').getAttribute('aria-current')).toBe('page')
  expect(sectionTab(root, 'local').getAttribute('aria-current')).toBeNull()
  expect(element(root, '.mod-settings-panel').textContent).toContain(t('mods.sidebar.noImporter'))
  expect(root.querySelector('.game-settings input')).toBeNull()
  sectionTab(root, 'remote').click()
  await vi.waitFor(() => expect(router.currentRoute.value.query.tab).toBe('remote'))
  expect(document.title).toBe(t('mods.pageTitle', { section: t('mods.nav.remote') }))
  // 本地是默认分区，不应把当前游戏参数也一同移除。
  sectionTab(root, 'local').click()
  await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ game: otherGame.id, from: 'home' }))
})

test('刷新保留忙碌提示和诊断，重新扫描后显示尚未安装的导入器', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  await localReady(root)
  const overview = element(root, '.overview-card')
  const refresh = button(overview, 'mods.actions.refresh')
  // 资源读取挂起时禁止再发起总览刷新。
  const catalog = Promise.withResolvers<GameResource[]>()
  host.gameResources.list.mockReturnValueOnce(catalog.promise)
  host.modManagement.read.mockResolvedValueOnce({ error: '状态读取失败', operationId: diagnosticId })
  refresh.click()
  await nextTick()
  expect(refresh.disabled).toBe(true)
  expect(overview.querySelector('.loading-spinner')).not.toBeNull()
  catalog.resolve([game, otherGame])
  await vi.waitFor(() => expect(notifications(`${t('migoto.readFailed')} [诊断 ${diagnosticId}]`)).toHaveLength(1))

  // 已登记导入器但还没有任务号时，只能前往库安装，不能提交导入。
  const uninstalled = { ...importer, taskId: undefined, deployment: undefined }
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [uninstalled] })
  refresh.click()
  const local = element(root, '.local-mods')
  await vi.waitFor(() => expect(local.textContent).toContain(t('mods.local.notInstalled', { game: game.name })))
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(button(local, 'mods.local.importMod').disabled).toBe(true)
  const openModsFolder = button(local, 'mods.local.openModsFolder')
  expect(openModsFolder.disabled).toBe(true)
  openModsFolder.click()
  expect(host.modManagement.openModFolder).not.toHaveBeenCalled()
  expect(element<HTMLAnchorElement>(local, 'a').getAttribute('href')).toBe('/library')
  expect(element(root, '.overview-card').textContent).toContain(t('mods.sidebar.notDeployed'))
})

test('同游戏重装会关闭旧卸载确认，即使新安装重新扫描到同一 ID', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const local = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  button(localRow(local, zebra.name), 'mods.local.actionUninstall').click()
  expect(dialog.open).toBe(true)

  // 模拟刷新在对话框打开期间收到新任务；新安装复用相同列表数据。
  const newTask = '9223372036854775807'
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, taskId: newTask }] })
  const refresh = button(element(root, '.overview-card'), 'mods.actions.refresh')
  // 直接派发事件模拟后台刷新，不依赖模态窗口外的鼠标交互。
  refresh.dispatchEvent(new MouseEvent('click'))
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenCalledWith(game.id, newTask, { kind: 'list' }, 'dx11'))
  await localReady(root)
  expect(dialog.open).toBe(false)
  expect(localRows(local)).toContain(zebra.name)
  button(dialog, 'mods.local.confirm').click()
  expect(host.modManagement.mods).toHaveBeenCalledWith(game.id, taskId, { kind: 'list' }, 'dx11')
  expect(host.modManagement.mods.mock.calls.every(([, , operation]) => operation.kind === 'list')).toBe(true)
})

test('从设置更改分配后刷新关闭旧卸载确认，同任务同名条目也不误操作', async () => {
  const host = workspaceHost()
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, capabilities: [
    ...(importer.capabilities ?? []), { mode: 'wwmi-dx12', workspace: 'dx12', dependencies: [] },
  ] }] })
  host.modManagement.mods.mockImplementation(async (_game, _task, _op, workspace) => [
    { ...zebra, relativePath: `Mod/${workspace.toUpperCase()}/Mods/Zebra` },
  ])
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  button(localRow(panel, zebra.name), 'mods.local.actionUninstall').click()
  expect(dialog.open).toBe(true)
  // 模拟另一个窗口已更改游戏分配，本窗口重新获得焦点。
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12', migotoEnabled: true } } })
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenCalledWith(game.id, taskId, { kind: 'list' }, 'dx12'))
  expect(element(root, '.sidebar-context').textContent).toContain(gameDirectory + '/Mod/DX12/Mods')
  expect(dialog.open).toBe(false)
  button(dialog, 'mods.local.confirm').click()
  expect(host.modManagement.mods.mock.calls.every(([, , operation]) => operation.kind === 'list')).toBe(true)
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test.each([
  ['dx11', 'dx11', 'tab=overtone&workspace=dx12&mode=overtone'],
  ['wwmi-dx12', 'dx12', 'tab=local&workspace=dx11&mode=dx11'],
] as const)('关闭加载后仍保留 %s 的分配，不使用旧链接代替', async (mode, workspace, query) => {
  const host = workspaceHost()
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, capabilities: [
    ...(importer.capabilities ?? []), { mode: 'wwmi-dx12', workspace: 'dx12', dependencies: [] },
  ] }] })
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { forceRenderer: true, migotoMode: mode, migotoEnabled: false } } })
  // 地址栏旧参数与已分配的模式刻意相反，加载和打开目录都应以档案为准。
  const { root, router } = await mountMods(host, '/mods?game=' + game.id + '&' + query)
  const panel = await localReady(root)
  expect(element(root, '.launch-link').textContent).toContain(t('mods.workspace.inactive'))
  expect(host.modManagement.mods.mock.calls.every(call => call[3] === workspace)).toBe(true)
  button(panel, 'mods.local.openModsFolder').click()
  // 打开根目录可能创建文件夹，须等待宿主重新核对档案。
  await vi.waitFor(() => expect(host.modManagement.openModFolder).toHaveBeenCalledWith(game.id, taskId, undefined, workspace))
  // 页面自身生成的链接应清除旧选择参数，避免把无效模式带到下次访问。
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ game: game.id, tab: 'settings' }))
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('侧栏搜索、网格和列表共享选择，筛选计数随搜索更新', async () => {
  const { root } = await mountMods(workspaceHost())
  const panel = await localReady(root)
  // 侧栏只承载游戏列表，桌面应用标识由已有的窗口外壳提供。
  const sidebar = element(root, '.mods__sidebar')
  expect(sidebar.textContent).not.toContain('SSMT4')
  button(sidebar, 'mods.workspace.search').click()
  await nextTick()
  await enter(element(sidebar, 'input'), 'HARB')
  expect([...sidebar.querySelectorAll('.game-picker button')].map(node => node.getAttribute('aria-label'))).toEqual([otherGame.name])
  // 只搜索游戏不会切换任务，视图重排也不重新读取列表。
  element<HTMLInputElement>(panel, `input[aria-label="${zebra.name}"]`).click()
  button(panel, 'mods.workspace.list').click()
  await enter(element(panel, 'input[type=search]'), 'zebra')
  expect(element(panel, '.mod-list').getAttribute('data-layout')).toBe('list')
  expect(element<HTMLInputElement>(panel, '.mod-row input').checked).toBe(true)
  expect([...panel.querySelectorAll('.segmented-group small')].map(node => node.textContent)).toEqual(['1', '1', '0'])
  button(panel, 'mods.workspace.grid').click()
  await nextTick()
  expect(element(panel, '.mod-list').getAttribute('data-layout')).toBe('grid')
  expect(localRows(panel)).toEqual([zebra.name])
})

test('同目录的多个加载器只显示实际分配的部署状态', async () => {
  const host = workspaceHost()
  // 同一工作区只有一个加载器已部署，页面不应把这条记录套用给另一个。
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{
    ...importer, dx12Deployments: ['dx12'], capabilities: [
      ...importer.capabilities ?? [], { mode: 'dx12', workspace: 'dx12', dependencies: [] },
      { mode: 'zzmidx12', workspace: 'dx12', dependencies: [] },
    ],
  }] })
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'zzmidx12', migotoEnabled: true } } })
  // 旧链接指向已部署的模式，任务目录相同时仍应核对档案中的完整模式 ID。
  const { root } = await mountMods(host, '/mods?game=arcade&mode=dx12')
  await localReady(root)
  expect(element(root, '.assigned-loader').textContent).toContain('ZZMIDX12')
  expect(element(root, '.overview-status').textContent).toContain(t('mods.sidebar.notDeployed'))
  expect(host.modManagement.mods.mock.calls.every(call => call[3] === 'dx12')).toBe(true)
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})
