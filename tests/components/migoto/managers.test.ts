import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { parseProfile, profileDefaults } from '@/features/games/profile'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { checkedMode, managerLabels, openManager } from './managerPage'
import { action, at, core, field, gimi, mixed, options, reshadeId, setValue, snapshot, t, taskId, waves, wwmiDx12, zenless } from './fixtures'

// 从父菜单内定位，不能把内容区遗留的第二份游戏选择器误当作子菜单。
function gameButtons(root: ParentNode) {
  return [...root.querySelectorAll<HTMLButtonElement>('#settings-mod-games .game-list button')]
}

test('Mod 功能管理按游戏列出可用管理器，切换面板和游戏只浏览对应的组件', async () => {
  const { root, page, router, migoto, read, save } = await openManager('overtone')
  const menu = at(root, '#settings-menu-experimental')
  const parent = at<HTMLButtonElement>(root, '[aria-controls="settings-menu-experimental"]')
  expect(parent.textContent?.trim()).toBe('高级实验性功能')
  expect(root.querySelector('#settings-menu-resources a[href*="3dmigoto"]')).toBeNull()
  const links = [...menu.querySelectorAll('a')]
  // 高级实验性功能只保留一个入口，管理器名称只出现在所选游戏的内部侧栏。
  expect(links.map(link => link.textContent?.trim())).toEqual(['Mod 功能管理'])
  expect(links[0]?.getAttribute('href')).toBe('/settings?section=mod-management')
  await vi.waitFor(() => expect(at(page, '.mode-button').textContent).toContain('Overtone'))
  expect(gameButtons(root).map(button => at(button, 'span').textContent)).toEqual(['原神', '鸣潮', '绝区零'])
  expect(gameButtons(root)[1]?.getAttribute('aria-current')).toBe('true')
  expect(page.querySelector('.game-list, .game-picker')).toBeNull()
  expect(managerLabels(page)).toEqual(['XXMI 管理', 'Overtone 管理', 'ReShade 管理'])
  expect(read).toHaveBeenCalledWith(waves.gameId)
  expect(read).not.toHaveBeenCalledWith(gimi.gameId)
  expect(migoto.local.mock.calls).toEqual([['native-library']])
  // 从旧收藏夹进入仍须定位到支持的游戏，面板上的链接则明确带上当前游戏。
  parent.click()
  await nextTick()
  expect(parent.getAttribute('aria-expanded')).toBe('false')
  await router.push('/settings?section=reshade')
  await vi.waitFor(() => expect(at(page, '.mode-button').textContent).toContain('WWMI-DX12'))
  expect(parent.getAttribute('aria-expanded')).toBe('true')
  expect(at(page, '.manager-sidebar a[aria-current="page"]').getAttribute('href')).toBe('/settings?section=reshade&game=' + waves.gameId)
  expect(migoto.local.mock.calls.slice(1)).toEqual([[wwmiDx12.package], [reshadeId], [waves.id]])
  // 原版和 Overtone 共用游戏 ID，不能把两个后端的依赖投影到同一张组件表。
  expect(at(page, '.component-table').textContent).toContain('ReShade')
  expect(page.querySelector('.mode-picker input')).toBeNull()

  // 从有 Overtone 的游戏切换到另一款游戏后，不能继续请求前一款游戏的包。
  gameButtons(root)[2]!.click()
  await vi.waitFor(() => expect(at(page, '.game-heading h3').textContent).toBe(zenless.gameName))
  expect(managerLabels(page)).toEqual(['XXMI 管理', 'ProjectBunny 管理'])
  at<HTMLAnchorElement>(page, '.manager-sidebar a[href*="section=projectbunny"]').click()
  await vi.waitFor(() => expect(at(page, '.mode-button').textContent).toContain('ProjectBunny'))
  expect(router.currentRoute.value.query.game).toBe(zenless.gameId)
  // ProjectBunny 同时支持基础模式和适配器，按模式切换要保留同一份库来源。
  const choices = [...page.querySelectorAll<HTMLInputElement>('.mode-picker input')]
  expect(choices.map(choice => choice.value)).toEqual(['dx12', 'zzmidx12'])
  choices[1]!.click()
  await vi.waitFor(() => expect(at(page, '.component-table').textContent).toContain('ZZMIDX12'))
  expect(migoto.local.mock.calls.flat()).toContain('bunny-library')

  gameButtons(root)[0]!.click()
  await vi.waitFor(() => expect(at(page, '.game-heading h3').textContent).toBe(gimi.gameName))
  expect(managerLabels(page)).toEqual(['XXMI 管理'])
  // 唯一的加载器直接展示基础设置和组件，无须再点进另一个子菜单。
  await vi.waitFor(() => expect(at(page, '.component-table').textContent).toContain('XXMI'))
  expect(gameButtons(root)).toHaveLength(3)
  expect(migoto.local.mock.calls.slice(-2)).toEqual([[core], [gimi.id]])
  expect(page.querySelector('.mode-picker')).toBeNull()
  expect(at(page, '.workspace-footer a[href*="/mods"]').getAttribute('href')).toContain(gimi.gameId)
  expect(at(page, '.bridge-program')).toBeTruthy()
  expect(at(page, '.deployment-summary')).toBeTruthy()
  expect(page.querySelectorAll('.more-options button')).toHaveLength(3)
  expect(field<HTMLSelectElement>(page, 'migoto.injection.method').value).toBe('hook')
  expect(save).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
})

test('指定游戏不支持目标管理器时不借用其他游戏，缺失或失效的游戏也不自动改选', async () => {
  const { page, root, router, migoto, save } = await openManager('overtone&game=' + gimi.gameId)
  expect(page.textContent).toContain(t('migoto.manager.noGames'))
  expect(managerLabels(page)).toEqual(['XXMI 管理'])
  expect(at(root, '.game-list [aria-current="true"] span').textContent).toBe(gimi.gameName)
  expect(page.querySelector('.game-workspace')).toBeNull()
  // 资源更新后旧链接里的游戏可能消失。保留游戏列表供重选，禁止操作列表首项。
  await router.push('/settings?section=mod-management&game=missing')
  expect(page.textContent).toContain(t('game.launch.migotoUnsupported'))
  expect(root.querySelector('.game-list [aria-current="true"]')).toBeNull()
  expect(managerLabels(page)).toEqual([])
  expect(page.querySelector('.game-workspace')).toBeNull()
  expect(migoto.local).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
})

test('全局关闭时仍可浏览游戏与基础设置，开启前不读取组件包', async () => {
  const { page, root, router, migoto } = await openManager('mod-management', { ...mixed, enabled: false })
  expect(gameButtons(root)).toHaveLength(3)
  gameButtons(root)[1]!.click()
  await vi.waitFor(() => expect(at(page, '.game-heading h3').textContent).toBe(waves.gameName))
  expect(router.currentRoute.value.query.game).toBe(waves.gameId)
  // 全局开关控制实际操作，不能让已登记的管理器从选择列表消失。
  expect(managerLabels(page)).toContain('Overtone 管理')
  at<HTMLAnchorElement>(page, '.manager-sidebar a[href*="section=overtone"]').click()
  await vi.waitFor(() => expect(at(page, '.mode-button').textContent).toContain('Overtone'))
  expect(page.textContent).toContain(t('migoto.global.disabled'))
  expect(at<HTMLInputElement>(page, '.game-heading input').disabled).toBe(true)
  expect(field(page, 'migoto.renderer.title')).toBeTruthy()
  expect(page.querySelector('.component-table, .deployment-summary')).toBeNull()
  expect(migoto.local).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
})

test('切换游戏和管理器保留本游戏的草稿，返回后仍可校验和撤回', async () => {
  const { page, root, router, migoto, save } = await openManager('mod-management&game=' + waves.gameId)
  const renderer = () => field<HTMLSelectElement>(page, 'migoto.renderer.title')
  await vi.waitFor(() => expect(renderer().value).toBe('auto'))
  await setValue(renderer(), 'dx12', 'change')
  // 未应用的 DX 选择不能缩窄管理器范围，切换到另一管理器也不能提交或清空它。
  at<HTMLAnchorElement>(page, '.manager-sidebar a[href*="section=reshade"]').click()
  const preset = await vi.waitFor(() => field<HTMLInputElement>(page, 'migoto.tool.preset'))
  await setValue(preset, 'invalid.txt')
  gameButtons(root)[0]!.click()
  await vi.waitFor(() => expect(at(page, '.game-heading h3').textContent).toBe(gimi.gameName))
  expect(renderer().value).toBe('auto')
  expect(gameButtons(root)[1]?.textContent).toContain(t('game.settings.unsaved'))
  // 浏览器历史应回到原游戏的 ReShade 面板，再切回 XXMI 检查共享草稿。
  router.back()
  await vi.waitFor(() => expect(field<HTMLInputElement>(page, 'migoto.tool.preset').value).toBe('invalid.txt'))
  at<HTMLAnchorElement>(page, '.manager-sidebar a[href*="section=xxmi"]').click()
  await vi.waitFor(() => expect(renderer().value).toBe('dx12'))
  expect(action(page, 'migoto.actions.save').disabled).toBe(true)
  expect(page.textContent).toContain(t('migoto.manager.invalidPaths'))
  action(page, 'migoto.actions.reset').click()
  await vi.waitFor(() => expect(renderer().value).toBe('auto'))
  expect(page.textContent).not.toContain(t('migoto.manager.invalidPaths'))
  expect(migoto.save).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
})

test('从原生库直接打开指定游戏的 Overtone 编辑器，关闭时保持原启动配置', async () => {
  const { page, save, migoto } = await openManager('overtone&game=' + waves.gameId + '&panel=advanced')
  // 等待异步载入后的编辑器，避免在游戏档案就绪前错过打开请求。
  await vi.waitFor(() => expect(at(page, 'dialog[open] .tool-editor').textContent).toContain('Overtone'))
  action(at(page, 'dialog[open]'), 'migoto.panel.done').click()
  await nextTick()
  expect(page.querySelector('dialog[open]')).toBeNull()
  expect(save).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
})

test('旧 3DMigoto 入口打开已启用的 Overtone，仍可浏览同一游戏的 XXMI', async () => {
  const initial: MigotoSnapshot = { ...snapshot, importers: [{ ...waves, dx12Deployments: ['overtone'], staleDeployments: ['wwmi-dx12'] }] }
  const { page, root, router, migoto, save, loaderCheck } = await openManager('3dmigoto', initial, { migotoMode: 'overtone', migotoEnabled: true })
  const toggle = await vi.waitFor(() => at<HTMLInputElement>(page, '.game-heading input'))
  expect(toggle.checked).toBe(true)
  expect(field<HTMLSelectElement>(page, 'migoto.renderer.title').disabled).toBe(true)
  expect(at(root, '.game-list [aria-current="true"] small').textContent).toBe('DX12')
  // 旧入口按已保存的模式定位，不能默认选中列表里的第一个加载器。
  expect(at(page, '.manager-sidebar [aria-current="page"]').textContent).toContain('Overtone')
  // 未部署的 DX11 不参与已经启用的 Overtone 预检。
  action(page, 'migoto.check.recheck').click()
  await vi.waitFor(() => expect(loaderCheck).toHaveBeenCalledOnce())
  expect(checkedMode(loaderCheck.mock.lastCall![1])).toBe('overtone')
  await router.push('/settings?section=xxmi')
  await vi.waitFor(() => expect(at(page, '.component-table').textContent).toContain('XXMI'))
  expect(managerLabels(page)).toEqual(['XXMI 管理', 'Overtone 管理', 'ReShade 管理'])
  expect(at<HTMLInputElement>(page, '.game-heading input').checked).toBe(false)
  // 切到 XXMI 只读取这个游戏的组件，旧的 Overtone 部署仍需保留。
  expect(migoto.local.mock.calls.slice(-2)).toEqual([[core], [waves.id]])
  expect(save).not.toHaveBeenCalled()
  expect(migoto.undeploy).not.toHaveBeenCalled()
})

test('浏览 ReShade 和保存专属配置都不改写启动模式，显式切换后按本页模式启用', async () => {
  const { page, root, migoto, save, loaderCheck } = await openManager('reshade')
  const apply = await vi.waitFor(() => action(page, 'migoto.actions.save'))
  // 仅因页面范围不同而预选的模式不能算作用户编辑，也不能让页脚出现待保存状态。
  expect(apply.disabled).toBe(true)
  // 模拟宿主回执。工具页不再写入公共游戏参数。
  const settings = { logging: false, performance: false, format: 'png' as const, effects: '', textures: '', screenshots: '', preset: '/tmp/game.ini' }
  const updated = { ...options, tools: { [waves.gameId]: { 'wwmi-dx12': settings } } }
  migoto.save.mockResolvedValue({ ...snapshot, importers: [{ ...waves, options: updated }] })
  action(page, 'migoto.panel.advanced').click()
  const dialog = at(page, 'dialog[open]')
  expect(dialog.textContent).not.toContain(t('migoto.bridge.arguments'))
  field<HTMLInputElement>(dialog, 'migoto.tool.logging').click()
  await nextTick()
  // 无效路径留在草稿供修正，不能提交后才发现无法生成会话。
  await setValue(field(dialog, 'migoto.tool.preset'), 'invalid.txt')
  expect(apply.disabled).toBe(true)
  await setValue(field(dialog, 'migoto.tool.preset'), settings.preset)
  expect(at(dialog, 'pre').textContent).toContain('Logging=0')
  action(dialog, 'migoto.panel.done').click()
  apply.click()
  await vi.waitFor(() => expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: waves.id, settings: updated }))
  await vi.waitFor(() => expect(at(root, '.game-list [aria-current="true"] small').textContent).not.toBe(t('game.settings.unsaved')))
  expect(save).not.toHaveBeenCalled()
  at<HTMLButtonElement>(page, '.game-heading button').click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  const saved = JSON.parse(save.mock.lastCall![1])
  expect(saved.launch).toEqual({ migotoMode: 'wwmi-dx12' })
  expect(saved).not.toHaveProperty('custom')
  // 宿主提交后才能开启，启用确认窗口不应再次提供 DX11 或 Overtone 作为选项。
  const toggle = at<HTMLInputElement>(page, '.game-heading input')
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  toggle.click()
  await vi.waitFor(() => expect(loaderCheck).toHaveBeenCalledOnce())
  expect(checkedMode(loaderCheck.mock.lastCall![1])).toBe('wwmi-dx12')
  expect(at(page, '.enable-picker').textContent).toContain('WWMI-DX12')
  expect(page.querySelector('.enable-picker input')).toBeNull()
})

test('没有匹配游戏时只展示本页历史部署，撤销回执不会影响其他模式', async () => {
  // 已从清单撤下的任务没有导入器 ID，只能根据原始任务和协议确定清理范围。
  const old = { gameId: 'old', taskId, mode: 'overtone' as const }
  const other = { gameId: 'elsewhere', taskId: '2', mode: 'dx11' as const }
  const { root, page, migoto } = await openManager('overtone', { ...snapshot, retiredDeployments: [old, other] })
  // 撤销入口也属于游戏子菜单。没有导入器时不能为这行任务提供新的部署面板。
  expect(at(root, '.game-list [aria-current="true"]').textContent).toContain(old.gameId)
  expect(page.textContent).toContain(old.gameId)
  expect(managerLabels(page)).toEqual([])
  expect(page.textContent).not.toContain(other.gameId)
  expect(page.querySelector('.game-workspace')).toBeNull()
  migoto.undeployRetired.mockResolvedValue({ ...snapshot, retiredDeployments: [other] })
  action(page, 'migoto.deployment.undeploy').click()
  await nextTick()
  action(at(page, 'dialog[open]'), 'migoto.panel.remove').click()
  // 重新读取的完整快照仍包含另一个模式，回执处理后不能把它重新显示出来。
  await vi.waitFor(() => expect(migoto.undeployRetired).toHaveBeenCalledExactlyOnceWith(old.gameId, taskId, old.mode))
  expect(page.textContent).not.toContain(other.gameId)
  expect(migoto.local).not.toHaveBeenCalled()
})

test('普通启动可锁定 DX 版本，所有受支持的加载器始终可见且不会自动部署', async () => {
  const { page, root, router, save, migoto } = await openManager('3dmigoto', { ...mixed, importers: [waves, gimi] })
  const renderer = await vi.waitFor(() => field<HTMLSelectElement>(page, 'migoto.renderer.title'))
  const expected = ['XXMI 管理', 'Overtone 管理', 'ReShade 管理']
  expect(renderer.value).toBe('auto')
  await setValue(renderer, 'dx11', 'change')
  expect(managerLabels(page)).toEqual(expected)
  action(page, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(gameButtons(root)[0]?.textContent).toContain('DX11'))
  const first = JSON.parse(save.mock.lastCall![1])
  expect(first.launch).toEqual({ forceRenderer: true, migotoMode: 'dx11' })
  expect(first.expected.launch.migotoEnabled).toBe(false)
  expect(managerLabels(page)).toEqual(expected)
  expect(field(page, 'migoto.injection.method')).toBeTruthy()
  // 应用前继续管理原加载器，应用后普通入口跟随新模式，已保存的 DX 不隐藏任何加载器。
  await setValue(renderer, 'dx12', 'change')
  expect(at(page, '.component-table').textContent).toContain('XXMI')
  action(page, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(at(page, '.mode-button').textContent).toContain('WWMI-DX12'))
  const second = parseProfile(save.mock.lastCall![1], profileDefaults(waves.gameId, waves.gameName))
  expect(second.launch).toMatchObject({ forceRenderer: true, migotoMode: 'wwmi-dx12' })
  expect(page.querySelector('.injection-row')).toBeNull()
  expect(managerLabels(page)).toEqual(expected)
  await router.push('/settings?section=xxmi')
  await vi.waitFor(() => expect(at(page, '.component-table').textContent).toContain('XXMI'))
  expect(at(root, '.game-list [aria-current="true"] span').textContent).toBe(waves.gameName)
  expect(field<HTMLSelectElement>(page, 'migoto.renderer.title').value).toBe('dx12')
  expect(gameButtons(root)).toHaveLength(2)
  expect(migoto.local.mock.calls.slice(-2)).toEqual([[core], [waves.id]])
  // 禁止为切换版本自动部署或删除旧组件。
  expect(migoto.deploy).not.toHaveBeenCalled()
  expect(migoto.undeploy).not.toHaveBeenCalled()
})

test('Overtone 语言和开发者选项可回读、撤回及单独恢复默认，保留同一游戏的 ReShade', async () => {
  // 同一导入器已有的预设不能随着 Overtone 恢复默认而丢失。
  const preset = { logging: true, performance: false, format: 'png' as const, textures: '', effects: '', screenshots: '', preset: '/tmp/keep.ini' }
  const prior = { ...options, tools: { [waves.gameId]: { 'wwmi-dx12': preset } } }
  const saved = { ...options, tools: { [waves.gameId]: { 'wwmi-dx12': preset, overtone: { language: 'en' as const, developer: true } } } }
  const initial = { ...snapshot, importers: [{ ...waves, options: prior }] }
  const { page, migoto, save } = await openManager('overtone', initial)
  const language = () => field<HTMLSelectElement>(page, 'migoto.tool.language')
  const apply = await vi.waitFor(() => action(page, 'migoto.actions.save'))
  await setValue(language(), 'en', 'change')
  field<HTMLInputElement>(page, 'migoto.tool.developer').click()
  await nextTick()
  expect(at(page, '.tool-editor pre').textContent).toContain('Language=en\nDeveloper=1')
  // 嵌套编辑不能直接修改上次读取的对象，否则撤回按钮也会丢失基线。
  expect(initial.importers[0]!.options).toEqual(prior)
  migoto.save.mockResolvedValueOnce({ ...snapshot, importers: [{ ...waves, options: saved }] })
  apply.click()
  await vi.waitFor(() => expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: waves.id, settings: saved }))
  await vi.waitFor(() => expect(action(page, 'migoto.tool.restore').disabled).toBe(false))
  // 对话框恢复的是工具出厂设置，页脚撤回的是尚未应用的修改。
  action(page, 'migoto.tool.restore').click()
  await nextTick()
  expect(language().value).toBe('auto')
  action(page, 'migoto.actions.reset').click()
  await nextTick()
  expect(language().value).toBe('en')
  action(page, 'migoto.tool.restore').click()
  await nextTick()
  migoto.save.mockResolvedValueOnce(initial)
  apply.click()
  await vi.waitFor(() => expect(migoto.save).toHaveBeenLastCalledWith({ importer: waves.id, settings: prior }))
  expect(save).not.toHaveBeenCalled()
})

test('ProjectBunny 两种模式各自继承模板，切换草稿不覆盖对方', async () => {
  const { page, migoto, save } = await openManager('projectbunny')
  // 两种模式共用一个管理页，切换会复用表单实例。
  const hunting = () => field<HTMLSelectElement>(page, 'migoto.tool.hunting')
  await vi.waitFor(() => expect(hunting().value).toBe(''))
  await setValue(hunting(), '2', 'change')
  await setValue(field(page, 'migoto.tool.foreground'), 'on', 'change')
  const choices = [...page.querySelectorAll<HTMLInputElement>('.mode-picker input')]
  choices[1]!.click()
  await vi.waitFor(() => expect(hunting().value).toBe(''))
  await setValue(field(page, 'migoto.tool.input'), 'off', 'change')
  expect(at(page, '.tool-editor pre').textContent).toContain('input=off')
  choices[0]!.click()
  await vi.waitFor(() => expect(hunting().value).toBe('2'))
  // 一次应用保留两份草稿，切回原模式时无需再保存游戏档案。
  const settings = { ...options, tools: { zenless: { dx12: { hunting: 2 as const, foreground: true }, zzmidx12: { input: false } } } }
  migoto.save.mockResolvedValue({ ...snapshot, importers: [{ ...zenless, options: settings }] })
  action(page, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: zenless.id, settings }))
  expect(save).not.toHaveBeenCalled()
})
