import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoEnableDialog from '@/components/games/MigotoEnableDialog.vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { MigotoMode } from '@/features/games/launch'
import { profileDefaults } from '@/features/games/profile'
import type { MigotoCheckResult } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { action, at, hostImporter, desktopMigoto, expectFailure, failure, field, gimi, options, projectBunny as dx12, setValue, snapshot, srmi, t, taskId, zzmidx12 } from './fixtures'

type Profiles = NonNullable<Window['ssmt4Desktop']>['gameProfiles']
type ProfileModeReply = { value: { launch: { migotoMode: MigotoMode } } }
const libraryPath = '/released/User files/d3d12.dll'

function radio(root: ParentNode, mode: MigotoMode) {
  return at<HTMLInputElement>(root, `.mode-picker input[type="radio"][value="${mode}"]`)
}

// 禁用可能继承自整个选项组；点击前需等可浏览的游戏工作区出现。
async function chooseMode(root: ParentNode, mode: MigotoMode) {
  const field = await vi.waitFor(() => {
    const choice = radio(root, mode)
    expect(choice.disabled || choice.closest('fieldset')?.disabled).toBe(false)
    return choice
  })
  field.click()
  await nextTick()
}

test.each(['dx12', 'zzmidx12'] as const)('按模式展示并手动保存旧版资源 DLL，游戏开关关闭时仍可检测（%s）', async mode => {
  // 旧资源只有发布信息，没有部署探测提供的 DLL 路径。
  const importer = mode === 'zzmidx12'
    ? hostImporter({ ...gimi, id: 'zzmi', name: 'ZZMI', gameId: 'zenless-zone-zero', dx12: { ...dx12, adapter: zzmidx12 } })
    : hostImporter({ ...gimi, dx12 })
  const initial = { ...snapshot, importers: [importer] }
  const migoto = desktopMigoto(initial)
  const newOptions = { ...options, dx12Library: libraryPath }
  // 只有保存选项后，宿主快照才会包含用户手选的路径。
  migoto.save.mockResolvedValue({ ...initial, importers: [{ ...importer, options: newOptions }] })
  const chooseGamePath = vi.fn().mockResolvedValue({ status: 'selected', path: libraryPath })
  // 不识别的档案字段也须原样保留，不能套用界面默认值后覆盖原件。
  const record = { info: { displayName: 'Custom title', customArtwork: '/art/a.png' },
    launch: { migotoEnabled: false, executable: '/game/client.exe' }, metadata: { label: 'retained' } }
  const read = vi.fn<Profiles['read']>().mockImplementation(async () => ({ value: record }))
  const save = vi.fn<Profiles['patch']>().mockImplementation(async (_, json) => {
    const update = JSON.parse(json)
    Object.assign(record.launch, update.launch)
    return { value: { profile: record, conflict: false } }
  })
  const loaderCheck = vi.fn<Profiles['loaderCheck']>().mockResolvedValue({ value: { ready: true, checks: [
    { id: 'projectbunny', status: 'verified', detail: libraryPath },
  ] } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: {
    modManagement: migoto, chooseGamePath, gameProfiles: { read, patch: save, loaderCheck },
  } } })

  const selecting = await vi.waitFor(() => radio(root, 'dx11'))
  // 档案未指定模式时从 DX11 开始，预览切换不会自动应用。
  expect(selecting.checked).toBe(true)
  expect(root.textContent).not.toContain(dx12.version)
  expect(root.textContent).not.toContain(t('migoto.mode.dx12LibraryHint'))
  expect(root.textContent).not.toContain('ModDX12')
  await chooseMode(root, mode)
  // 同一渲染器可以用单独 DLL 或适配包；两种旧登记都保留操作系统文件选择器。
  const file = field<HTMLInputElement>(root, 'migoto.mode.dx12Library')
  expect(root.textContent).not.toContain(t('migoto.mode.dx11Settings'))
  expect(save).not.toHaveBeenCalled()
  expect(root.textContent).toContain(dx12.version)
  expect(root.textContent).toContain(dx12.sha256)
  // ZZMIDX12 的配置摘要不是共享 DX12 DLL 的摘要，两者需各自显示。
  if (mode === 'zzmidx12') {
    const digest = [...root.querySelectorAll('dt')].find(label => label.textContent === t('migoto.mode.zzmidx12ConfigDigest'))
    expect(digest?.nextElementSibling?.textContent).toBe(zzmidx12.sha256)
    const libraryDigest = [...root.querySelectorAll('dt')].find(label => label.textContent === t('migoto.mode.dx12LibraryDigest'))
    expect(libraryDigest?.nextElementSibling?.textContent).toBe(dx12.sha256)
  }
  expect(root.textContent).toContain(`/launcher/data/Game/${taskId}/Mod/DX12/Mods`)
  expect(loaderCheck).not.toHaveBeenCalled()
  at<HTMLButtonElement>(file.closest('.editor-field')!, 'button').click()
  await vi.waitFor(() => expect(file.value).toBe(libraryPath))
  expect(chooseGamePath).toHaveBeenCalledExactlyOnceWith('file')
  // 路径选择器只改草稿，不能用旧 DLL 的检测回执为新路径放行。
  const recheck = action(root, 'migoto.check.recheck')
  expect(recheck.disabled).toBe(true)
  expect(root.textContent).toContain(t('migoto.check.saveLibraryFirst'))
  expect(loaderCheck).not.toHaveBeenCalled()

  // 关闭 Mod 时允许保存首选项；这里不能顺便启用游戏或保存资源路径。
  const saveMode = action(root, 'migoto.mode.save')
  saveMode.click()
  const label = mode === 'zzmidx12' ? 'ZZMIDX12 · DX12' : 'ProjectBunny · DX12'
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.mode.savedMode', { mode: label })))
  expect(save.mock.lastCall![0]).toBe(importer.gameId)
  // 输入只含当前选择，完整档案的扩展字段由宿主维护。
  const change = JSON.parse(save.mock.lastCall![1])
  expect(change.launch).toEqual({ migotoMode: mode })
  expect(record).toEqual({ info: { displayName: 'Custom title', customArtwork: '/art/a.png' },
    launch: { executable: '/game/client.exe', migotoEnabled: false, migotoMode: mode }, metadata: { label: 'retained' } })
  expect(migoto.save).not.toHaveBeenCalled()
  // 模式和资源分别保存；检测使用资源保存回执里的已登记路径。
  action(root, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(recheck.disabled).toBe(false))
  expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: importer.id, settings: newOptions })
  recheck.click()
  // 只有保存资源路径后，宿主才检查用户刚选的文件。
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.check.status.verified')))
  const [checkedGame, checkedProfile] = loaderCheck.mock.lastCall!
  const checked = JSON.parse(checkedProfile)
  expect(checkedGame).toBe(importer.gameId)
  expect(checked.launch).toMatchObject({ migotoEnabled: false, migotoMode: mode })
  expect(root.textContent).toContain(t('migoto.check.rendererNotTested'))
  // 路径改回旧值不等于文件没有变化，不能恢复上一次的通过状态。
  await setValue(file, '/new/d3d12.dll')
  expect(recheck.disabled).toBe(true)
  expect(root.textContent).not.toContain(t('migoto.check.ready'))
  // 隐藏但未保存的 DLL 不参与 DX11 检测，返回 DX12 时仍是本游戏的草稿。
  await chooseMode(root, 'dx11')
  expect(recheck.disabled).toBe(false)
  expect(root.textContent).not.toContain(t('migoto.check.saveLibraryFirst'))
  await chooseMode(root, mode)
  const retainedFile = field<HTMLInputElement>(root, 'migoto.mode.dx12Library')
  expect(retainedFile.value).toBe('/new/d3d12.dll')
  await setValue(retainedFile, libraryPath)
  expect(root.textContent).not.toContain(t('migoto.check.ready'))
  recheck.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.check.ready')))
  // Bridge 路径属于公共配置，但同样是当前检测结果的前置条件。
  await setValue(field<HTMLInputElement>(root, 'migoto.bridge.executable'), '/new/ssmt4-bridge.exe')
  expect(recheck.disabled).toBe(true)
  expect(root.textContent).not.toContain(t('migoto.check.ready'))
})

test('游戏本体冲突阻止 3DMigoto 通过预检', async () => {
  const profile = profileDefaults(gimi.gameId, gimi.name)
  const rejected = { ...failure, errorCode: 'MOD_WORKSPACE_BODY_CONFLICT' }
  const loaderCheck = vi.fn<Profiles['loaderCheck']>().mockResolvedValue(rejected)
  const { root } = await mountSurface(MigotoEnableDialog, {
    props: { gameId: gimi.gameId, importer: gimi, profile },
    globals: { ssmt4Desktop: { gameProfiles: { loaderCheck } } },
  })

  const dialog = at<HTMLDialogElement>(root, 'dialog[open]')
  const error = await vi.waitFor(() => at(dialog, '[role="alert"]'))
  expectFailure(error, 'migoto.workspace.bodyConflict')
  expect(dialog.textContent).not.toContain(t('migoto.check.ready'))
  expect(action(dialog, 'migoto.mode.enable').disabled).toBe(true)
})

test('管理页只浏览已启用游戏的其他导入器；更换游戏时丢弃未返回的检测', async () => {
  const first = hostImporter({ ...gimi, dx12, options: { ...options, dx12Library: libraryPath } })
  const second = { ...srmi, gameName: 'Second registered game' }
  const migoto = desktopMigoto({ ...snapshot, importers: [first, second] })
  const read = vi.fn<Profiles['read']>().mockImplementation(async (id) => ({ value: { launch: { migotoEnabled: id === first.gameId } } }))
  const save = vi.fn<Profiles['patch']>().mockResolvedValue({ value: { profile: { launch: { migotoMode: 'dx12' } }, conflict: false } })
  const previous = Promise.withResolvers<{ value: MigotoCheckResult }>()
  // 第二次检测跨越切换游戏；旧游戏的异步结果不能填入新的设置卡。
  const loaderCheck = vi.fn<Profiles['loaderCheck']>()
    .mockResolvedValueOnce(failure)
    .mockReturnValueOnce(previous.promise)
    .mockResolvedValue({ value: { ready: true, checks: [] } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } } })

  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.mode.changeHint')))
  // 可重新检查正在使用的模式，也可浏览其他模式，但不能修改已保存的选择。
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  action(root, 'migoto.check.recheck').click()
  const error = await vi.waitFor(() => at(root, '[role="alert"]'))
  expectFailure(error, 'migoto.check.failed')
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  // 暂时查看 DX12 不代表已启用的游戏改用了 DX12；标签显示宿主已保存的模式。
  await chooseMode(root, 'dx12')
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(root.textContent).toContain(t('migoto.mode.savedMode', { mode: 'GIMI · DX11' }))
  expect(root.textContent).toContain(dx12.version)
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(loaderCheck).toHaveBeenCalledOnce()
  action(root, 'migoto.check.recheck').click()

  const games = field<HTMLSelectElement>(root, 'migoto.injection.importer')
  await setValue(games, second.id, 'change')
  await vi.waitFor(() => expect(radio(root, 'dx12').disabled).toBe(true))
  previous.resolve({ value: { ready: true, checks: [{ id: 'projectbunny', status: 'verified', detail: libraryPath }] } })
  await previous.promise
  await nextTick()
  // 第二款游戏未安装 DX12；上款游戏的通过详情不能显示在它下面。
  expect(root.textContent).not.toContain(libraryPath)
  expect(root.textContent).toContain(t('migoto.mode.dx12Unavailable'))
  expect(save).not.toHaveBeenCalled()

  await setValue(games, first.id, 'change')
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.mode.changeHint')))
  expect(radio(root, 'dx11').checked).toBe(true)
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(save).not.toHaveBeenCalled()
})

test('同一未安装导入器在登记和重绑后只读取、保存当前游戏档案', async () => {
  const source = hostImporter({ ...srmi, dx12 })
  const first = { ...source, gameName: 'Registered' }
  const second = { ...first, gameId: 'another-game' }
  const initial = { ...snapshot, importers: [source, gimi] }
  const migoto = desktopMigoto(initial)
  // 刷新和保存回执更新登记绑定，但导入器及空任务号始终未变。
  migoto.read.mockResolvedValueOnce(initial).mockResolvedValue({ ...snapshot, importers: [first, gimi] })
  const updatedOptions = { ...options, arguments: '--edited' }
  migoto.save.mockResolvedValue({ ...snapshot, importers: [{ ...second, options: updatedOptions }, gimi] })
  const read = vi.fn<Profiles['read']>().mockImplementation(async id => ({
    value: { launch: { migotoMode: id === first.gameId ? 'dx12' : 'dx11' } },
  }))
  const save = vi.fn<Profiles['patch']>().mockResolvedValue({ value: { profile: { launch: { migotoMode: 'dx12' } }, conflict: false } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save } } } })
  const games = await vi.waitFor(() => field<HTMLSelectElement>(root, 'migoto.injection.importer'))
  await vi.waitFor(() => expect(radio(root, 'dx11').checked).toBe(true))
  // 有资源登记但没有档案时可查看依赖，不能借这个动作创建游戏档案。
  await chooseMode(root, 'dx12')
  expect(root.textContent).toContain(dx12.sha256)
  expect(read).not.toHaveBeenCalled()
  await setValue(games, gimi.id, 'change')
  await vi.waitFor(() => expect(read).toHaveBeenCalledWith(gimi.gameId))
  await setValue(games, source.id, 'change')
  await vi.waitFor(() => expect(radio(root, 'dx12').checked).toBe(true))
  // 普通设置的保存回执也可能带来新绑定；不能继续操作之前读取的档案。
  await setValue(field<HTMLInputElement>(root, 'migoto.bridge.arguments'), updatedOptions.arguments)
  action(root, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(radio(root, 'dx11').checked).toBe(true))
  await chooseMode(root, 'dx12')
  action(root, 'migoto.mode.save').click()
  // 保存必须落在第二款游戏，而不是卡片初次加载时的绑定。
  await vi.waitFor(() => expect(save).toHaveBeenCalledExactlyOnceWith(second.gameId, expect.stringContaining('"migotoMode":"dx12"')))
})

test('EFMI-Vulkan 只对登记来源说明不可用，不改变已保存模式或下载资源', async () => {
  const vulkan = { importer: 'efmi-vulkan', version: 'v0.2.1' } as const
  const efmi = hostImporter({ ...srmi, id: 'efmi', name: 'EFMI', gameId: 'endfield', gameName: 'Arknights: Endfield', vulkan })
  const migoto = desktopMigoto({ ...snapshot, importers: [gimi, efmi] })
  const save = vi.fn<Profiles['patch']>()
  const read = vi.fn<Profiles['read']>().mockResolvedValue({ value: { launch: { migotoMode: 'dx11' } } })
  const loaderCheck = vi.fn<Profiles['loaderCheck']>()
  const enqueueLoaderRelease = vi.fn()
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: {
    modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck }, downloads: { enqueueLoaderRelease },
  } } })
  // Vulkan 只是登记来源的能力说明，不会添加新的可选项或发起下载。
  const games = await vi.waitFor(() => field<HTMLSelectElement>(root, 'migoto.injection.importer'))
  const reason = t('migoto.mode.efmiUnavailable', { version: vulkan.version })
  expect(root.textContent).not.toContain(reason)
  await setValue(games, efmi.id, 'change')
  await vi.waitFor(() => expect(radio(root, 'dx11').checked).toBe(true))
  expect(root.textContent).toContain(reason)
  expect(root.textContent).toContain('UMU-Proton 11')
  expect(root.querySelector('input[value="efmi-vulkan"], input[value="zzmidx12"], input[value="wwmi-dx12"]')).toBeNull()
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(save).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
  expect(loaderCheck).not.toHaveBeenCalled()
  expect(enqueueLoaderRelease).not.toHaveBeenCalled()
})

test('等待读档后才请求所选模式资源；旧游戏档案晚回不会覆盖当前工作区', async () => {
  const current = hostImporter({ ...srmi, gameName: 'Second registered game', dx12: { ...dx12, package: 'projectbunny' as const } })
  const migoto = desktopMigoto({ ...snapshot, importers: [gimi, current] })
  // 让第一款游戏最后返回，区分真正的游戏隔离与碰巧按提交顺序完成。
  const previous = Promise.withResolvers<ProfileModeReply>()
  const read = vi.fn<Profiles['read']>().mockReturnValueOnce(previous.promise)
    .mockResolvedValue({ value: { launch: { migotoMode: 'dx12' } } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read } } } })
  await vi.waitFor(() => expect(read).toHaveBeenCalledExactlyOnceWith(gimi.gameId))
  expect(root.querySelector(`[role="radiogroup"][aria-label="${t('migoto.injection.method')}"]`)).toBeNull()
  expect(root.textContent).not.toContain(t('migoto.bridge.arguments'))
  expect(migoto.local).not.toHaveBeenCalled()
  expect(migoto.releases).not.toHaveBeenCalled()

  await setValue(field<HTMLSelectElement>(root, 'migoto.injection.importer'), current.id, 'change')
  await vi.waitFor(() => expect(radio(root, 'dx12').checked).toBe(true))
  expect(read.mock.calls).toEqual([[gimi.gameId], [current.gameId]])
  vi.useFakeTimers()
  previous.resolve({ value: { launch: { migotoMode: 'dx11' } } })
  // 等待档案读取链和 Vue 刷新完成，不设置实际等待时间。
  await vi.advanceTimersByTimeAsync(0)
  expect(radio(root, 'dx12').checked).toBe(true)
  expect(root.textContent).toContain(dx12.sha256)
  // 两款游戏都有 DX11 包；即使只短暂挂载了错误模式，也会留下这次无关的请求。
  expect(migoto.local.mock.calls).toEqual([['projectbunny']])
  expect(migoto.releases.mock.calls).toEqual([['projectbunny']])
})

test('原生游戏可浏览其他已登记资源，但不能保存模式', async () => {
  const migoto = desktopMigoto({ ...snapshot, importers: [hostImporter({ ...gimi, dx12 })] })
  const read = vi.fn<Profiles['read']>().mockResolvedValue({ value: { runtime: { mode: 'native' } } })
  const save = vi.fn<Profiles['patch']>()
  const loaderCheck = vi.fn<Profiles['loaderCheck']>()
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } } })
  // 资源是否可浏览取决于资源登记，保存启动选择则还取决于运行方式。
  await chooseMode(root, 'dx12')
  expect(root.textContent).toContain(t('migoto.mode.nativeHint'))
  expect(root.textContent).toContain(dx12.sha256)
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(save).not.toHaveBeenCalled()
  expect(loaderCheck).not.toHaveBeenCalled()
})

test('宿主发现较新的游戏模式时使用冲突回执刷新界面', async () => {
  const importer = hostImporter({ ...gimi, dx12: { ...dx12, adapter: zzmidx12 } })
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  // 另一个界面在管理卡打开后保存的模式优先，不能由旧草稿覆盖。
  const latest = Promise.withResolvers<Awaited<ReturnType<Profiles['patch']>>>()
  const read = vi.fn<Profiles['read']>().mockResolvedValueOnce({ value: { launch: { migotoMode: 'dx11' } } })
  const save = vi.fn<Profiles['patch']>().mockReturnValueOnce(latest.promise)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save } } } })
  await chooseMode(root, 'dx12')
  action(root, 'migoto.mode.save').click()
  await nextTick()
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(radio(root, 'dx11').closest('fieldset')?.disabled).toBe(true)
  latest.resolve({ value: { profile: { launch: { migotoMode: 'zzmidx12' } }, conflict: true } })
  await vi.waitFor(() => expect(radio(root, 'zzmidx12').checked).toBe(true))
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(save).toHaveBeenCalledOnce()
  expect(read).toHaveBeenCalledOnce()
})

test('档案校验失败时不挂载默认资源；重读恢复到真实的已保存模式', async () => {
  const migoto = desktopMigoto({ ...snapshot, importers: [hostImporter({ ...gimi, dx12 })] })
  const read = vi.fn<Profiles['read']>()
    .mockResolvedValueOnce({ value: { launch: { migotoMode: 'invalid' } } })
    .mockResolvedValue({ value: { launch: { migotoMode: 'dx12' } } })
  const save = vi.fn<Profiles['patch']>()
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save } } } })
  const notice = await vi.waitFor(() => at(document.body, '.el-notification.app-feedback'))
  expect(notice.textContent).toContain(t('game.profile.readFailed'))
  expect(root.querySelector('input[value="dx11"]')).toBeNull()
  expect(root.textContent).not.toContain(t('migoto.bridge.arguments'))
  expect(migoto.local).not.toHaveBeenCalled()
  expect(migoto.releases).not.toHaveBeenCalled()
  // 恢复后应按宿主返回的模式初始化，而不能把读档失败当作首次配置。
  action(notice, 'settings.retry').click()
  await vi.waitFor(() => expect(radio(root, 'dx12').checked).toBe(true))
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  expect(save).not.toHaveBeenCalled()
})
