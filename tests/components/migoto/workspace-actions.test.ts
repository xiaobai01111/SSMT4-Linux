import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import { mountSurface } from '../support/mount'
import { installStatus, resource } from '../games/fixtures'
import { action, at, desktopMigoto, expectFailure, failure, field, gimi, hostImporter, options, projectBunny, setValue, snapshot, srmi, t, taskId } from './fixtures'

type Profiles = NonNullable<Window['ssmt4Desktop']>['gameProfiles']

test('从管理页启用前检测，确认关闭后才刷新部署，原有档案字段保持不变', async () => {
  const record = { launch: { migotoEnabled: false, migotoMode: 'dx11' }, data: { pinned: true } }
  const read = vi.fn().mockImplementation(async () => ({ value: record }))
  const save = vi.fn<Profiles['patch']>().mockImplementation(async (_, json) => {
    // 隔离模拟宿主的存储副本，下一次读取得到上次真正发布的内容。
    const update = JSON.parse(json)
    Object.assign(record.launch, update.launch)
    return { value: { profile: record, conflict: false } }
  })
  const loaderCheck = vi.fn<Profiles['loaderCheck']>().mockResolvedValue({ value: { ready: true, checks: [] } })
  const migoto = desktopMigoto({ ...snapshot, importers: [{ ...gimi, deployment: { library: 'v1', importer: 'v2' } }] })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } } })
  const toggle = await vi.waitFor(() => at<HTMLInputElement>(root, '.game-heading input'))
  toggle.click()
  const confirm = await vi.waitFor(() => action(at(root, 'dialog[open]'), 'migoto.mode.enable'))
  // 只打开检查不会发布档案或改变开关。
  expect(loaderCheck).toHaveBeenCalledTimes(1)
  expect(toggle.checked).toBe(false)
  expect(save).not.toHaveBeenCalled()
  confirm.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  expect(record).toEqual({ launch: { migotoEnabled: true, migotoMode: 'dx11' }, data: { pinned: true } })
  expect(migoto.read).toHaveBeenCalledTimes(2)

  // 取消关闭不应触发宿主清理；真正关闭后使用新的部署快照。
  toggle.click()
  const dialog = at(root, 'dialog[open]')
  expect(dialog.textContent).toContain(gimi.gameName)
  action(dialog, 'game.common.cancel').click()
  expect(save).toHaveBeenCalledTimes(1)
  expect(toggle.checked).toBe(true)
  migoto.read.mockResolvedValueOnce(snapshot)
  toggle.click()
  action(dialog, 'migoto.panel.disableGame').click()
  await vi.waitFor(() => expect(at(root, '.deployment-summary').textContent).toContain(t('migoto.workspace.notDeployedShort')))
  expect(toggle.checked).toBe(false)
  expect(migoto.read).toHaveBeenCalledTimes(3)
  expect(save.mock.calls.map(([id]) => id)).toEqual([gimi.gameId, gimi.gameId])
})

test('启用检查后启动配置发生变化，旧检测不能授权覆盖新档案', async () => {
  // 让档案在检查结束后由其他入口创建，模拟同时编辑。
  const read = vi.fn().mockResolvedValue({ value: null })
  const latest = { launch: { executable: '/new/client.exe' } }
  const save = vi.fn().mockResolvedValue({ value: { profile: latest, conflict: true } })
  const loaderCheck = vi.fn().mockResolvedValue({ value: { ready: true, checks: [] } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: desktopMigoto(), gameProfiles: { read, patch: save, loaderCheck } } } })
  const toggle = await vi.waitFor(() => at<HTMLInputElement>(root, '.game-heading input'))
  toggle.click()
  // 确认针对首次读取的档案，宿主冲突回执中返回的可执行文件需要重新检测。
  const confirm = await vi.waitFor(() => action(at(root, 'dialog[open]'), 'migoto.mode.enable'))
  confirm.click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  expect(read).toHaveBeenCalledOnce()
  const change = JSON.parse(save.mock.lastCall![1])
  expect(change.expected.launch.executable).toBe('')
  expect(toggle.checked).toBe(false)
})

test('应用按游戏保留模式和参数，导入器保存失败时不继续写入启动模式', async () => {
  const first = hostImporter({ ...gimi, dx12: projectBunny })
  const initial = { ...snapshot, importers: [first, srmi] }
  const migoto = desktopMigoto(initial)
  const read = vi.fn().mockResolvedValue({ value: null })
  const save = vi.fn().mockResolvedValue({ value: { profile: { launch: { migotoMode: 'dx12' } }, conflict: false } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save } } } })
  // 只操作宽窗口中的游戏列表，窄窗口的下拉选择另有草稿测试覆盖。
  const games = await vi.waitFor(() => at(root, '.game-list'))
  const pick = () => at<HTMLButtonElement>(games, 'button[aria-current="false"]').click()
  const args = () => field<HTMLInputElement>(root, 'migoto.bridge.arguments')
  const apply = action(root, 'migoto.actions.save')
  await setValue(args(), '--custom')
  at<HTMLInputElement>(root, '.mode-picker input[value="dx12"]').click()
  await nextTick()
  // 列表上的未保存标记须跟着所属游戏，来源切换不能把修改带到下一行。
  pick()
  await vi.waitFor(() => expect(args().value).toBe(''))
  expect(apply.disabled).toBe(true)
  expect(games.textContent).toContain(t('game.settings.unsaved'))
  // 回到同一个任务，应同时恢复路径以外的参数和预览模式。
  pick()
  await vi.waitFor(() => expect(at(root, '.mode-button').textContent).toContain('DX12'))
  expect(args().value).toBe('--custom')
  expect(apply.disabled).toBe(false)
  // 应用过程中先保存当前导入器，重试只能由用户触发。
  migoto.save.mockResolvedValueOnce(failure).mockResolvedValueOnce({
    ...initial, importers: [{ ...first, options: { ...options, arguments: '--custom' } }, srmi],
  })
  apply.click()
  await vi.waitFor(() => expectFailure(at(root, '[role="alert"]'), 'migoto.saveFailed'))
  expect(save).not.toHaveBeenCalled()
  apply.click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledTimes(1))
  // 切换导入器不会隐式发起启用检测或开启游戏开关。
  const stored = JSON.parse(save.mock.lastCall![1])
  expect(stored.launch).toEqual({ migotoMode: 'dx12' })
  expect(stored.expected.launch.migotoEnabled).toBe(false)
  expect(apply.disabled).toBe(true)
})

test('安装入口只打开对应游戏，关闭后重读任务并保留导入器草稿', async () => {
  const game = resource(srmi.gameId, 'Second game')
  const uninstalled = { ...srmi, gameName: game.name }
  const migoto = desktopMigoto({ ...snapshot, importers: [uninstalled] })
  const read = vi.fn().mockResolvedValue({ value: null })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: installStatus({ gameId: game.id }) }) }
  // 目录顺序与当前游戏不同，不能按数组首项选择安装目标。
  const gameResources = { artwork: vi.fn().mockResolvedValue(null), list: vi.fn().mockResolvedValue([resource(), game]) }
  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, gameResources, downloads, gameProfiles: { read } } },
  })
  const args = () => field<HTMLInputElement>(root, 'migoto.bridge.arguments')
  await vi.waitFor(() => expect(args().value).toBe(''))
  await setValue(args(), '--before-install')
  action(root, 'migoto.panel.install').click()
  const editor = await vi.waitFor(() => at<HTMLDialogElement>(root, 'dialog.game-editor[open]'))
  expect(at(editor, '#editor-chapter').textContent).toBe(t('game.settings.installTab'))
  expect(read.mock.calls.every(([id]) => id === game.id)).toBe(true)
  // 任务是在安装面板中登记的。关闭时必须更新路径并继续禁用未确认的部署。
  migoto.read.mockResolvedValueOnce({ ...snapshot, importers: [{ ...uninstalled, taskId: '1234' }] })
  action(editor, 'game.common.close').click()
  await vi.waitFor(() => expect(root.textContent).toContain('/3DMigoto/1234/Importer'))
  expect(args().value).toBe('--before-install')
  expect(migoto.deploy).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
})

test('功能入口跟随草稿、还原和工作区切换，摘要不泄露启动参数', async () => {
  const importer = hostImporter({ ...gimi, dx12: projectBunny })
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  const read = vi.fn().mockResolvedValue({ value: null })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read } } } })
  // 弹窗关闭后仍驻留在页面中，因此这里只匹配用户无需打开弹窗就能读到的文本。
  const links = await vi.waitFor(() => at(root, '.more-options'))
  const advanced = action(links, 'migoto.panel.advanced'), files = action(links, 'migoto.panel.files')
  const direct = t('migoto.bridge.method.direct')
  expect(advanced.textContent).toContain(direct)
  expect(files.textContent).toContain(t('migoto.panel.workspace', { api: 'DX11' }))

  // 启动方式和延迟读取未提交的设置，关闭弹窗只保留草稿。
  advanced.click()
  const dialog = at(root, 'dialog[open]')
  await setValue(field(dialog, 'migoto.bridge.method'), 'shell', 'change')
  await setValue(field(dialog, 'migoto.bridge.delay'), '750')
  action(dialog, 'migoto.panel.done').click()
  expect(advanced.textContent).toContain(t('migoto.bridge.method.shell'))
  expect(advanced.textContent).toContain(t('migoto.bridge.delayValue', { n: 750 }))
  action(root, 'migoto.actions.reset').click()
  await nextTick()
  expect(advanced.textContent).toContain(direct)

  // DX12 只暴露启动参数是否存在，不回显参数或上一个模式的进程选项。
  at<HTMLButtonElement>(root, '.mode-button').click()
  at<HTMLInputElement>(root, '.mode-picker input[value="dx12"]').click()
  await vi.waitFor(() => expect(advanced.textContent).toContain(t('migoto.panel.noArguments')))
  // 返回保留预览，不会替用户保存。文件面板与主入口指向同一工作区。
  action(at(root, 'dialog[open]'), 'migoto.mode.back').click()
  expect(root.querySelector('dialog[open]')).toBeNull()
  files.click()
  const folders = at<HTMLDialogElement>(root, 'dialog[open]')
  expect(at(folders, '.managed-path').textContent).toBe(`/launcher/data/Game/${taskId}/Mod/DX12/Mods`)
  action(folders, 'game.common.close').click()
  await setValue(field(root, 'migoto.bridge.arguments'), '--custom-argument')
  expect(advanced.textContent).toContain(t('migoto.panel.hasArguments'))
  expect(links.textContent).not.toContain('--custom-argument')
  expect(advanced.textContent).not.toContain(direct)
  expect(files.textContent).toContain(t('migoto.panel.workspace', { api: 'DX12' }))
  expect(migoto.save).not.toHaveBeenCalled()
})

test('依赖入口呈现当前报告，路径变化后立即撤销旧的通过状态', async () => {
  const read = vi.fn().mockResolvedValue({ value: null })
  const pending = Promise.withResolvers<{ value: { ready: boolean, checks: [] } }>()
  const loaderCheck = vi.fn().mockReturnValueOnce(pending.promise).mockResolvedValueOnce(failure)
  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: desktopMigoto(), gameProfiles: { read, loaderCheck } } },
  })
  const link = await vi.waitFor(() => action(at(root, '.more-options'), 'settings.dependencies.title'))
  // 页面只观察检查进度，展开入口本身并不触发额外的宿主工作。
  expect(link.textContent).toContain(t('migoto.panel.unchecked'))
  link.click()
  expect(loaderCheck).not.toHaveBeenCalled()
  const dialog = at(root, 'dialog[open]')
  expect(dialog.textContent).toContain(t('migoto.panel.unchecked'))
  expect(dialog.textContent).toContain('GIMI · DX11')
  action(dialog, 'migoto.check.recheck').click()
  // 检测在面板关闭后才完成，回执应更新入口，不能自动重新打开面板。
  action(dialog, 'game.common.close').click()
  await nextTick()
  expect(link.textContent).toContain(t('migoto.check.pending'))
  pending.resolve({ value: { ready: true, checks: [] } })
  await vi.waitFor(() => expect(link.textContent).toContain(t('settings.dependencies.available')))

  // 还原为相同的路径也不能证明文件内容未变，必须显式重检。
  await setValue(field(root, 'migoto.bridge.executable'), '/new/bridge.exe')
  expect(link.textContent).toContain(t('migoto.panel.applyFirst'))
  action(root, 'migoto.actions.reset').click()
  await nextTick()
  expect(link.textContent).toContain(t('migoto.panel.unchecked'))
  link.click()
  action(dialog, 'migoto.check.recheck').click()
  await vi.waitFor(() => expect(link.textContent).toContain(t('migoto.panel.checkFailed')))
  // 检查接口失败与检查成功但缺少组件需要不同的提示，原始错误留在诊断链路。
  expect(link.textContent).not.toContain(failure.error)
  loaderCheck.mockResolvedValueOnce({ value: { ready: false, checks: [] } })
  action(dialog, 'migoto.check.recheck').click()
  await vi.waitFor(() => expect(link.textContent).toContain(t('migoto.panel.notReady')))
})
