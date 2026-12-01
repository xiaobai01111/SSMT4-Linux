import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { GameResource } from '../../../src/desktop/bridge'
import {
  button, diagnosticId, element, enter, game, gameDirectory, importer, localReady, localRow, localRows,
  mountMods, notifications, otherGame, sectionTab, select, snapshot, t, taskId, workspaceHost, zebra,
} from './workspace'

const savedCover = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'
const catalogCover = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aKgAAAABJRU5ErkJggg=='

test('总览使用个人封面与游戏名称，错误的封面回退到目录图像', async () => {
  const host = workspaceHost()
  // 个人封面和资源底图必须共存，才能验证出错后的候选顺序。
  host.gameResources.artwork.mockImplementation(async (_game, role) => role === 'background' ? catalogCover : null)
  host.gameProfiles.read.mockImplementation(async id => ({ value: id === game.id ? {
    info: { displayName: 'Custom Arcade', cover: savedCover }, launch: { migotoEnabled: true },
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
  expect([...overview.querySelectorAll('.stat-value')].map(node => node.textContent)).toEqual(['2', '1', '2', '1'])
  expect(overview.textContent).toContain(t('mods.overview.totalGamesDesc', { pinned: 1 }))
  expect(element(root, '.sidebar-context').textContent).toContain(t('mods.sidebar.deployed'))
  expect(element(root, '.sidebar-context').textContent).toContain(gameDirectory + '/Mod')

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
  // URL 指定游戏时，下拉需更新深链接并清理组件的旧选择。
  await select(element<HTMLSelectElement>(root, '.game-picker select'), otherGame.id)
  await vi.waitFor(() => expect(router.currentRoute.value.query.game).toBe(otherGame.id))
  expect(search.value).toBe('')
  expect(button(local, 'mods.local.disableSelected').disabled).toBe(true)
  expect(dialog.open).toBe(false)
  // 切换后尝试触发旧确认，不能把旧游戏的动作转交给新游戏。
  button(dialog, 'mods.local.confirm').click()
  expect(host.migoto.mods.mock.calls.every(([, , operation]) => operation.kind === 'list')).toBe(true)
  expect(local.textContent).toContain(t('mods.local.noImporter', { game: otherGame.name }))
  expect(element(root, '.sidebar-context').textContent).toContain(t('mods.sidebar.noImporter'))
  expect(element<HTMLAnchorElement>(local, 'a').getAttribute('href')).toBe('/settings?section=3dmigoto')

  // 切分区时继续沿用同一款无导入器的游戏。
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ game: otherGame.id, tab: 'settings', from: 'home' }))
  expect(sectionTab(root, 'settings').getAttribute('aria-current')).toBe('page')
  expect(sectionTab(root, 'local').getAttribute('aria-current')).toBeNull()
  expect(element(root, '.mod-settings-panel').textContent).toContain(t('game.launch.migotoUnavailable'))
  expect(element<HTMLInputElement>(root, '.game-toggle-control input').disabled).toBe(true)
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
  host.migoto.read.mockResolvedValueOnce({ error: '状态读取失败', operationId: diagnosticId })
  refresh.click()
  await nextTick()
  expect(refresh.disabled).toBe(true)
  expect(overview.querySelector('.loading-spinner')).not.toBeNull()
  catalog.resolve([game, otherGame])
  await vi.waitFor(() => expect(notifications(`${t('migoto.readFailed')} [诊断 ${diagnosticId}]`)).toHaveLength(1))

  // 已登记导入器但还没有任务号时，只能前往库安装，不能提交导入。
  const uninstalled = { ...importer, taskId: undefined, deployment: undefined }
  host.migoto.read.mockResolvedValue({ ...snapshot, importers: [uninstalled] })
  refresh.click()
  const local = element(root, '.local-mods')
  await vi.waitFor(() => expect(local.textContent).toContain(t('mods.local.notInstalled', { game: game.name })))
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(button(local, 'mods.local.importMod').disabled).toBe(true)
  const openModsFolder = button(local, 'mods.local.openModsFolder')
  expect(openModsFolder.disabled).toBe(true)
  openModsFolder.click()
  expect(host.migoto.openModFolder).not.toHaveBeenCalled()
  expect(element<HTMLAnchorElement>(local, 'a').getAttribute('href')).toBe('/library')
  expect(element(root, '.sidebar-context').textContent).toContain(t('mods.sidebar.notDeployed'))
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
  host.migoto.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, taskId: newTask }] })
  const refresh = button(element(root, '.overview-card'), 'mods.actions.refresh')
  // 直接派发事件模拟后台刷新，不依赖模态窗口外的鼠标交互。
  refresh.dispatchEvent(new MouseEvent('click'))
  await vi.waitFor(() => expect(host.migoto.mods).toHaveBeenCalledWith(game.id, newTask, { kind: 'list' }))
  await localReady(root)
  expect(dialog.open).toBe(false)
  expect(localRows(local)).toContain(zebra.name)
  button(dialog, 'mods.local.confirm').click()
  expect(host.migoto.mods).toHaveBeenCalledWith(game.id, taskId, { kind: 'list' })
  expect(host.migoto.mods.mock.calls.every(([, , operation]) => operation.kind === 'list')).toBe(true)
})
