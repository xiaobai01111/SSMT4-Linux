import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoEnableDialog from '@/components/games/MigotoEnableDialog.vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { MigotoMode } from '@/features/games/launch'
import { parseProfile, profileDefaults } from '@/features/games/profile'
import { mountSurface } from '../support/mount'
import { action, at, hostImporter, desktopMigoto, field, gimi, options, projectBunny, setValue, snapshot, t, taskId, wwmi, wwmiDx12, zzmidx12 } from './fixtures'

type Profiles = NonNullable<Window['ssmt4Desktop']>['gameProfiles']

function expectWwmiRegistration(root: ParentNode) {
  // 附件已登记与 Bridge 支持是两个不同的状态，不能显示通用的未登记提示。
  expect(root.textContent).toContain('WWMI-DX12-RT · DX12')
  expect(root.textContent).toContain(t('migoto.mode.wwmiDx12Registered', { version: wwmi.dx12Status.version }))
  expect(root.textContent).not.toContain(t('migoto.mode.dx12Unavailable'))
}

function modeChoice(root: ParentNode, mode: MigotoMode) {
  return at<HTMLInputElement>(root, `fieldset input[type="radio"][value="${mode}"]`)
}

async function openWwmiEnable(mode: MigotoMode) {
  const profile = profileDefaults(wwmi.gameId, '鸣潮')
  profile.launch.migotoMode = mode
  const onConfirm = vi.fn<(mode: MigotoMode) => void>()
  const loaderCheck = vi.fn<Profiles['loaderCheck']>().mockResolvedValue({ value: { ready: true, checks: [] } })
  // 游戏设置与 Mod 页面共用这个对话框；检查仍通过实际的档案桥接接口发出。
  const { root } = await mountSurface(MigotoEnableDialog, {
    props: { gameId: wwmi.gameId, profile, importer: wwmi, onConfirm },
    globals: { ssmt4Desktop: { gameProfiles: { loaderCheck } } },
  })
  return { dialog: at<HTMLDialogElement>(root, 'dialog[open]'), onConfirm, loaderCheck }
}

test('受管 ProjectBunny 不要求另选 DLL，保存 Bridge 设置时保留旧路径', async () => {
  const libraryPath = '/released/User files/d3d12.dll'
  const importer = hostImporter({ ...gimi, id: 'zzmi', name: 'ZZMI', gameId: 'zenless-zone-zero',
    dx12: { ...projectBunny, package: 'projectbunny' as const, adapter: zzmidx12 }, options: { ...options, dx12Library: libraryPath } })
  const initial = { ...snapshot, importers: [importer] }
  const migoto = desktopMigoto(initial)
  const saved = { ...importer.options, arguments: '--example' }
  migoto.save.mockResolvedValue({ ...initial, importers: [{ ...importer, options: saved }] })
  // 提供桌面选文件能力，避免把浏览器预览缺失的按钮误判为新版组件库行为。
  const chooseGamePath = vi.fn()
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, chooseGamePath } } })
  await vi.waitFor(() => modeChoice(root, 'zzmidx12'))
  expect(root.textContent).not.toContain(t('migoto.mode.managedLibraryHint'))
  expect(root.textContent).not.toContain(libraryPath)
  modeChoice(root, 'zzmidx12').click()
  await nextTick()
  // 已保存的 DLL 只读展示；Bridge 仍可独立配置。
  expect(root.textContent).toContain(t('migoto.mode.managedLibraryHint'))
  expect(root.textContent).toContain(t('migoto.mode.legacyLibrary'))
  expect(root.textContent).toContain(libraryPath)
  expect(root.textContent).not.toContain(t('migoto.mode.dx12LibraryHint'))
  expect([...root.querySelectorAll('label')].map(label => label.textContent?.trim())).not.toContain(t('migoto.mode.dx12Library'))
  expect(field(root, 'migoto.bridge.executable').closest('.editor-field')?.querySelector('button')).toBeTruthy()
  // 资源和 Bridge 设置不依赖档案桥；缺的是保存游戏启动模式的能力。
  expect(root.textContent).toContain(t('migoto.mode.profileUnavailable'))
  expect([...root.querySelectorAll('button')].map(button => button.textContent?.trim())).not.toContain(t('migoto.mode.save'))
  // 保存没有修改 DLL 的设置时，不能借受管安装迁移或清空旧路径。
  await setValue(field<HTMLInputElement>(root, 'migoto.bridge.arguments'), saved.arguments)
  action(root, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: importer.id, settings: saved }))
})

test.each([true, false])('WWMI DX12 登记只显示信息（本地游戏已登记：%s）', async registered => {
  // 来源属于资源清单；本地游戏登记只决定能否读取和保存档案。
  const importer = { ...wwmi, ...(registered ? { gameName: '鸣潮', taskId } : {}) }
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  const read = vi.fn<Profiles['read']>().mockResolvedValue({ value: { launch: { migotoMode: 'dx12' } } })
  const save = vi.fn<Profiles['patch']>()
  const loaderCheck = vi.fn<Profiles['loaderCheck']>()
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } } })
  const choice = await vi.waitFor(() => modeChoice(root, 'dx12'))
  expectWwmiRegistration(root)
  expect(choice.labels?.[0]?.textContent).toContain('WWMI-DX12-RT · DX12')
  expect(choice.disabled).toBe(true)
  expect(root.querySelector('input[value="wwmi-dx12"]')).toBeNull()
  // 即使旧档案保存了 DX12，登记信息也不会让检测或保存操作可用。
  if (registered) {
    await vi.waitFor(() => expect(choice.checked).toBe(true))
    expect(action(root, 'migoto.check.recheck').disabled).toBe(true)
    expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  } else {
    expect(choice.closest('fieldset')?.disabled).toBe(false)
    expect(modeChoice(root, 'dx11').checked).toBe(true)
    // 未登记游戏只能浏览资源，不能借另一个游戏的档案初始化选择。
    expect(read).not.toHaveBeenCalled()
  }
  expect(loaderCheck).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
})

test('原版 WWMI-DX12 由独立登记提供，保留旧 DX12 档案并检测用户明确选择的模式', async () => {
  // 原版和 RT 可同时登记；旧后端的档案不是选择了原版。
  const importer = hostImporter({ ...wwmi, wwmiDx12, gameName: '鸣潮', taskId })
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  const defaults = profileDefaults(wwmi.gameId, importer.gameName)
  const stored = { launch: { migotoMode: 'dx12', migotoEnabled: false, args: '--keep-wwmi' } }
  const read = vi.fn<Profiles['read']>().mockResolvedValue({ value: stored })
  const save = vi.fn<Profiles['patch']>().mockResolvedValue({ value: { profile: { launch: { ...stored.launch, migotoMode: wwmiDx12.package } }, conflict: false } })
  const loaderCheck = vi.fn<Profiles['loaderCheck']>().mockResolvedValue({ value: { ready: false, checks: [
    { id: 'wwmiDx12', status: 'verified' },
    { id: 'wwmi', status: 'verified' },
    { id: 'reshade', status: 'missing' },
  ] } })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } } })
  const legacy = await vi.waitFor(() => {
    const field = modeChoice(root, 'dx12')
    expect(field.checked).toBe(true)
    return field
  })
  expect(legacy.disabled).toBe(true)
  expectWwmiRegistration(root)
  expect(root.textContent).not.toContain(t('migoto.mode.wwmiDx12Hint'))
  expect(root.textContent).not.toContain(wwmiDx12.sha256)
  expect(root.textContent).not.toContain('ProjectBunny')
  expect(root.textContent).not.toContain('ModDX12')
  expect(loaderCheck).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()

  // 只有明确选择原版后，才把其独立的固定版本和共享目录显示出来。
  modeChoice(root, wwmiDx12.package).click()
  await nextTick()
  expect(root.textContent).toContain(t('migoto.mode.wwmiDx12Hint'))
  expect(root.textContent).toContain(t('migoto.mode.wwmiDx12PackageHint'))
  expect(root.textContent).toContain(wwmiDx12.sha256)
  // 原版与 DX11 各自只展示本模式的工作区。
  expect(root.textContent).toContain(`/launcher/data/Game/${taskId}/Mod/DX12/Mods`)
  expect(root.textContent).not.toContain('ModDX12')
  expect(loaderCheck).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
  const recheck = action(root, 'migoto.check.recheck')
  const fallback = field<HTMLInputElement>(root, 'migoto.paths.packageDirectory')
  // 依赖检查读取已保存的 WWMI 路径，不能用旧路径的回执判断新目录。
  await setValue(fallback, '/edited/wwmi')
  expect(recheck.disabled).toBe(true)
  expect(root.textContent).toContain(t('migoto.check.saveWwmiPackageFirst'))
  await setValue(fallback, '')
  expect(recheck.disabled).toBe(false)
  recheck.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.check.notReady')))
  for (const id of ['wwmiDx12', 'wwmi', 'reshade']) expect(root.textContent).toContain(t(`migoto.check.item.${id}`))
  expect(root.textContent).toContain(t('migoto.check.rendererNotTested'))
  const [checkedGame, checked] = loaderCheck.mock.lastCall!
  expect(checkedGame).toBe(wwmi.gameId)
  expect(parseProfile(checked, defaults).launch.migotoMode).toBe(wwmiDx12.package)

  // 缺少 ReShade 也可保存导入器偏好，但不能顺便开启游戏的 Mod 开关。
  action(root, 'migoto.mode.save').click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  const [savedGame, payload] = save.mock.lastCall!
  expect(savedGame).toBe(wwmi.gameId)
  const change = JSON.parse(payload)
  expect(change.expected.launch).toMatchObject(stored.launch)
  expect(change.launch).toEqual({ migotoMode: wwmiDx12.package })
})

test('鸣潮已选 DX11 时无需重复选择，仍需确认开启', async () => {
  const { dialog, onConfirm } = await openWwmiEnable('dx11')
  expectWwmiRegistration(dialog)
  expect(dialog.textContent).toContain('WWMI · DX11')
  expect(dialog.querySelector('input[type="radio"]')).toBeNull()
  const confirm = action(dialog, 'migoto.mode.enable')
  // 检测就绪不等于用户已同意启用。
  await vi.waitFor(() => expect(confirm.disabled).toBe(false))
  expect(onConfirm).not.toHaveBeenCalled()
  confirm.click()
  expect(onConfirm).toHaveBeenCalledExactlyOnceWith('dx11')
})

test.each(['dx12', 'zzmidx12'] as const)('鸣潮保留不可用的旧模式（%s），直到用户主动选择 DX11', async mode => {
  const { dialog, onConfirm, loaderCheck } = await openWwmiEnable(mode)
  expectWwmiRegistration(dialog)
  const previous = modeChoice(dialog, mode)
  expect(previous.disabled).toBe(true)
  expect(previous.checked).toBe(true)
  const confirm = action(dialog, 'migoto.mode.enable')
  // 不能为一个用户尚未选择的后端取得通过回执。
  expect(confirm.disabled).toBe(true)
  expect(loaderCheck).not.toHaveBeenCalled()
  modeChoice(dialog, 'dx11').click()
  await vi.waitFor(() => expect(confirm.disabled).toBe(false))
  // 检查送到宿主的档案，而非仅检查按钮状态，才能发现沿用了旧后端的请求。
  expect(loaderCheck).toHaveBeenCalledOnce()
  const [checkedGame, checked] = loaderCheck.mock.lastCall!
  expect(checkedGame).toBe(wwmi.gameId)
  expect(parseProfile(checked, profileDefaults(wwmi.gameId, '鸣潮')).launch).toMatchObject({ migotoEnabled: true, migotoMode: 'dx11' })
  confirm.click()
  expect(onConfirm).toHaveBeenCalledExactlyOnceWith('dx11')
})
