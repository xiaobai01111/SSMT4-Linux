import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { remoteHost } from './remote'
import { button, element, enter, game, gameDirectory, importer, mountMods, sectionTab, select, snapshot, t, taskId } from './workspace'

// 故意让原生库的条目数量与默认 INI 工作区不同。
const revision = 'a'.repeat(64)
const entry = { id: 'coat', name: 'White coat', object: 'model', relativePath: 'character/model/coat', enabled: true, hasCover: true }
const state = { entries: [entry], presets: ['Default'], current: 'Default', revision }

async function nativeView(launch = { migotoMode: 'overtone', migotoEnabled: true }, data = state, overrides: Partial<typeof importer> = {}) {
  // 使用同一任务的在线目录，才能验证原生库浏览与通用库下载的权限边界。
  const source = remoteHost()
  const overtoneMods = vi.fn().mockResolvedValue(data)
  const commonMods = source.modManagement.mods
  const mods = (...args: Parameters<typeof commonMods>) => args[3] === 'overtone' ? overtoneMods(...args) : commonMods(...args)
  const openModAssets = vi.fn().mockResolvedValue({ path: '/native' })
  const host = { ...source, modManagement: { ...source.modManagement, mods, openModAssets } }
  const overtone = { version: '26.1211.0', game: 'example', library: 'Example', argument: '-dx12',
    releaseUrl: '', dxgiSha256: '', d3d12Sha256: '', startSha256: '' }
  // 资源同时提供原生库、通用库及不同版本，旧路由参数不得覆盖分配。
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, overtone, capabilities: [
    ...importer.capabilities ?? [], { mode: 'wwmi-dx12', workspace: 'dx12', dependencies: [] },
    { mode: 'overtone', workspace: 'dx12', dependencies: [] },
  ], ...overrides }] })
  host.gameProfiles.read.mockResolvedValue({ value: { launch } })
  const { root } = await mountMods(host, '/mods?tab=local&workspace=dx11&mode=wwmi-dx12')
  await vi.waitFor(() => expect(element(root, '.overtone-panel').textContent).toContain(entry.name))
  return { host, root, panel: element(root, '.overtone-panel'), openModAssets, overtoneMods, commonMods }
}

test('原生模式按已分配加载器打开独立列表，旧路由不改变游戏档案', async () => {
  const { root, panel, host, openModAssets, overtoneMods, commonMods } = await nativeView()
  expect(element(root, '.sidebar-context').textContent).toContain(gameDirectory + '/Mod/DX12/Overtone/Library/Example')
  expect(element(root, '.assigned-loader').textContent).toContain('Overtone')
  expect(element(panel, '.configure').getAttribute('href')).toBe('/settings?section=overtone&game=' + game.id + '&panel=advanced')
  expect(sectionTab(root, 'local').getAttribute('aria-current')).toBe('page')
  expect(element(root, '.sidebar-shortcut').getAttribute('href')).toBe('/settings?section=overtone&game=' + game.id)
  button(panel, 'mods.local.openModsFolder').click()
  // 打开原生库会尝试创建缺失目录，等档案复核完毕再检查宿主请求。
  await vi.waitFor(() => expect(openModAssets).toHaveBeenCalledWith(game.id, taskId, 'overtone'))
  // 操作只回传标识及版本。取消系统文件选择不清空当前结果。
  overtoneMods.mockResolvedValueOnce(null)
  button(panel, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(overtoneMods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import' }, 'overtone'))
  expect(panel.textContent).toContain(entry.name)
  expect(root.querySelector('.modes-menu')).toBeNull()
  expect(commonMods).not.toHaveBeenCalled()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('浏览 Overtone 时单独显示原生库部署、档案启动模式和当前任务统计', async () => {
  // 既有的 DX11 部署不能让 Overtone 看起来已就绪。列表也只统计原生条目。
  const launch = { migotoMode: 'overtone', migotoEnabled: false }
  const other = { ...entry, name: 'Boots', id: 'boots', enabled: false, hasCover: false }
  const { root, panel } = await nativeView(launch, { ...state, entries: [entry, other] })
  const status = element(root, '.overview-status').textContent
  expect(status).toContain(t('mods.overtone.deployment') + ' · ' + t('mods.sidebar.notDeployed'))
  expect(status).toContain(t('migoto.mode.savedMode', { mode: 'Overtone · DX12' }))
  expect(element(root, '.assigned-loader').textContent).toContain('Overtone · DX12')
  // 搜索只影响可见条数，不改变总数和搭配数量。
  await enter(element(panel, 'input[type=search]'), 'Boots')
  expect(panel.querySelectorAll('.mod-row')).toHaveLength(1)
  expect(panel.textContent).toContain(t('mods.overtone.filtered', { count: 1, total: 2 }))
  expect([...root.querySelectorAll('.stat-value')].map(item => item.textContent)).toEqual(['2', '1', '1', '1'])
})

test('已过期的 Overtone 部署不显示就绪，封面预览只向当前任务索取对应图片', async () => {
  const { panel, root, overtoneMods } = await nativeView(undefined, state, { dx12Deployments: ['overtone'], staleDeployments: ['overtone'] })
  expect(element(root, '.overview-status').textContent).toContain(t('migoto.panel.stale'))
  // 无可见性通知时，点击封面也能在同一对话框加载完整图片。
  const image = 'data:image/png;base64,AAAA'
  overtoneMods.mockResolvedValueOnce({ image })
  element<HTMLButtonElement>(panel, 'button.cover').click()
  await vi.waitFor(() => expect(element(panel, 'dialog[open] img').getAttribute('src')).toBe(image))
  expect(overtoneMods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'cover', id: entry.id }, 'overtone')
})

test('进入可视区域才读取原生封面，预览复用图片，离屏后释放', async () => {
  // 不依赖模拟 DOM 的布局。按实际的可见性通知顺序驱动单张封面。
  const disconnect = vi.fn()
  const update = vi.fn<(visible: boolean) => void>()
  vi.stubGlobal('IntersectionObserver', class {
    disconnect = disconnect
    constructor(private notify: (entries: { isIntersecting: boolean }[]) => void) {}
    observe(target: Element) {
      if (target.matches('button.cover')) update.mockImplementation(isIntersecting => this.notify([{ isIntersecting }]))
    }
  })
  const { panel, overtoneMods } = await nativeView()
  expect(overtoneMods).toHaveBeenCalledOnce()
  const source = 'data:image/png;base64,AAAA'
  overtoneMods.mockResolvedValueOnce({ image: source })
  update(true)
  await vi.waitFor(() => expect(element(panel, 'button.cover img').getAttribute('src')).toBe(source))
  element<HTMLButtonElement>(panel, 'button.cover').click()
  await nextTick()
  expect(element(panel, 'dialog[open] img').getAttribute('src')).toBe(source)
  // 一次列表，一张封面。关闭预览后滚动出视口，不保留图片或重复请求。
  expect(overtoneMods).toHaveBeenCalledTimes(2)
  button(panel, 'game.common.close').click()
  expect(element<HTMLDialogElement>(panel, 'dialog').open).toBe(false)
  update(false)
  await nextTick()
  expect(panel.querySelector('button.cover img')).toBeNull()
  await enter(element(panel, 'input[type=search]'), 'unmatched')
  expect(disconnect).toHaveBeenCalledOnce()
})

test('原生启停、过滤、移除确认与游戏返回后的刷新使用同一份快照', async () => {
  const { panel, overtoneMods } = await nativeView()
  // 可按角色筛选。移出原生库前必须先禁用当前项。
  const search = element<HTMLInputElement>(panel, 'input[type=search]')
  await enter(search, 'other')
  expect(panel.textContent).toContain(t('mods.overtone.noMatches'))
  await enter(search, 'model')
  expect(button(panel, 'mods.overtone.remove').disabled).toBe(true)
  // 禁用后再移除，使用最新版本；游戏外修改导致待确认的选择过期。
  const off = { ...state, entries: [{ ...entry, enabled: false }], revision: 'b'.repeat(64) }
  overtoneMods.mockResolvedValueOnce(off)
  element<HTMLButtonElement>(panel, '[role=switch]').click()
  await vi.waitFor(() => expect(button(panel, 'mods.overtone.remove').disabled).toBe(false))
  expect(overtoneMods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'toggle', id: 'coat', enabled: false, revision }, 'overtone')
  button(panel, 'mods.overtone.remove').click()
  await nextTick()
  const dialog = element<HTMLDialogElement>(panel, 'dialog')
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain(entry.relativePath)
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(overtoneMods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'list' }, 'overtone')
})

test('另存搭配不会用同名覆盖，原生读取失败后只能刷新', async () => {
  const { panel, overtoneMods } = await nativeView()
  // 搭配另存以修剪后的名称判断冲突。
  const name = element<HTMLInputElement>(panel, 'form input')
  await enter(name, 'Default')
  expect(button(panel, 'mods.overtone.save').disabled).toBe(true)
  await enter(name, 'Night')
  // 模拟其他编辑者已经写入搭配，拒绝保留仍可操作的旧按钮。
  overtoneMods.mockResolvedValueOnce({ error: 'stale' })
  button(panel, 'mods.overtone.save').click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.overtone.changeFailed')))
  expect(overtoneMods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'save', name: 'Night', revision }, 'overtone')
  button(panel, 'mods.actions.refresh').click()
  await vi.waitFor(() => expect(panel.textContent).toContain(entry.name))
})

test('原生库切换下载与设置保持上下文，不允许自行切换至通用库', async () => {
  const { root, host, openModAssets, commonMods } = await nativeView()
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(element(root, '.directory-list').textContent).toContain('Overtone/Library/Example'))
  const settings = element(root, '.game-settings')
  expect(settings.textContent).toContain('v26.1211.0')
  expect(settings.querySelector('input')).toBeNull()
  button(settings, 'mods.settings.openDirectory').click()
  await vi.waitFor(() => expect(openModAssets).toHaveBeenCalledWith(game.id, taskId, 'overtone'))
  expect(host.modManagement.openModFolder).not.toHaveBeenCalled()
  sectionTab(root, 'remote').click()
  await vi.waitFor(() => expect(element(root, '.remote-mods').textContent).toContain(t('mods.workspace.nativeDownload')))
  const choose = await vi.waitFor(() => button(root, 'mods.remote.chooseFile'))
  expect(choose.disabled).toBe(true)
  expect(host.remoteMods.details).not.toHaveBeenCalled()
  expect(root.querySelector('.remote-mods .alert button')).toBeNull()
  sectionTab(root, 'local').click()
  await vi.waitFor(() => expect(root.querySelector('.overtone-panel')).not.toBeNull())
  expect(commonMods).not.toHaveBeenCalled()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('通用偏好的默认筛选也作用于重新打开的 Overtone 原生库', async () => {
  // 当前窗口中的所有游戏共用此键，退出测试时还原完整偏好，避免后续用例继承筛选。
  const key = 'ssmt4.mod-preferences.v1'
  const previous = localStorage.getItem(key)
  onTestFinished(() => {
    if (previous === null) localStorage.removeItem(key)
    else localStorage.setItem(key, previous)
  })
  // 同一角色下准备两种启停状态，排除角色筛选造成的假阳性。
  const other = { ...entry, id: 'skirt', name: 'Blue skirt', enabled: false }
  const { root } = await nativeView(undefined, { ...state, entries: [entry, other] })
  sectionTab(root, 'settings').click()
  const filter = await vi.waitFor(() => element<HTMLSelectElement>(root, 'select[id$="-default-filter"]'))
  await select(filter, 'disabled')
  // 等偏好写入后切回原生库，仅停用项应当保留在列表中。
  await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(key)!).defaultFilter).toBe('disabled'))
  sectionTab(root, 'local').click()
  const panel = await vi.waitFor(() => element(root, '.overtone-panel'))
  expect(panel.textContent).toContain(other.name)
  expect(panel.textContent).not.toContain(entry.name)
})

test('资源只剩历史原生库元数据时不借用其他已登记库', async () => {
  // 模拟更新后的资源撤销能力，但旧版原生库名称和部署记录依然存在。
  const { root, host, overtoneMods, commonMods } = await nativeView()
  const current = await host.modManagement.read()
  if ('error' in current) throw new Error(current.error)
  const restored = { ...current.importers[0]!, capabilities: importer.capabilities }
  host.modManagement.read.mockResolvedValue({ ...snapshot, importers: [restored] })
  overtoneMods.mockClear()
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(root.textContent).toContain(t('mods.workspace.unavailable')))
  expect(root.querySelector('.overtone-panel')).toBeNull()
  expect(commonMods).not.toHaveBeenCalled()
  expect(overtoneMods).not.toHaveBeenCalled()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})

test('原生库导入前复核分配，已改回通用库时不提交也不转交旧导入', async () => {
  // 不发送窗口聚焦事件，单独验证写入路径本身也会发现外部变更。
  const { root, host, panel, overtoneMods, commonMods } = await nativeView()
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: true } } })
  overtoneMods.mockClear()
  button(panel, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(root.querySelector('.local-mods')).not.toBeNull())
  expect(overtoneMods).not.toHaveBeenCalled()
  expect(commonMods.mock.calls.every(call => call[2].kind === 'list')).toBe(true)
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})
