import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoBridge, MigotoSnapshot, ModAssetInspection } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { action, at, hostImporter, desktopMigoto, expectFailure, failure, field, gimi, projectBunny, setValue, snapshot, t, taskId, zzmidx12 } from './fixtures'

// 不同工作区分别绑定自己的任务号；路径由任务而不是界面展示名决定。
const zzz = hostImporter({
  ...gimi, id: 'zzmi', name: 'ZZMI', gameId: 'zenless-zone-zero', gameName: '绝区零',
  dx12: { ...projectBunny, adapter: zzmidx12 },
})
const wwmi = hostImporter({ ...gimi, id: 'wwmi', name: 'WWMI', gameId: 'wuthering-waves', gameName: '鸣潮', taskId: '21' })

async function mountDirectories(...importers: MigotoSnapshot['importers']) {
  const migoto = {
    ...desktopMigoto({ ...snapshot, importers }),
    inspectModAssets: vi.fn<MigotoBridge['inspectModAssets']>(),
    openModAssets: vi.fn<MigotoBridge['openModAssets']>(),
  }
  // 把开启游戏和检查启动依赖留作独立观察点，资源检查不能误用这两条通路。
  const read = vi.fn(async (id: string) => ({ value: { launch: { migotoMode: id === zzz.gameId ? 'dx12' : 'dx11' } } }))
  const gameProfiles = { read, save: vi.fn(), launch: vi.fn(), loaderCheck: vi.fn() }
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles } } })
  await vi.waitFor(() => directory(root))
  const select = field<HTMLSelectElement>(root, 'migoto.injection.importer')
  return { root, select, migoto, gameProfiles }
}

function directory(root: ParentNode) {
  // 管理页还有其他路径与状态；断言限定到真正负责本次回执的区域。
  return action(root, 'migoto.assets.check').closest('section')!
}

function entries(dir: ParentNode) {
  return [...dir.querySelectorAll('li')].map(entry => entry.textContent)
}

test('绝区零检查专用目录；仅在明确打开时允许创建，之后可重新检查可见条目', async () => {
  const { root, migoto, gameProfiles } = await mountDirectories(zzz)
  const dir = directory(root)
  const preview = `/launcher/data/Game/${taskId}/Mod/DX12/Mods`
  // 布局迁移后宿主返回的规范路径可以不同于点击前的展示路径。
  const path = `/canonical/data/Game/${taskId}/Mod/DX12/Mods`
  const check = action(dir, 'migoto.assets.check')
  const open = action(dir, 'migoto.assets.open')
  // 暂停只读请求，覆盖用户在结果尚未返回时立即点“打开”的时序。
  const missing = Promise.withResolvers<ModAssetInspection>()
  migoto.inspectModAssets.mockReturnValueOnce(missing.promise)
    .mockResolvedValueOnce({ path, exists: true, entries: [] })
    .mockResolvedValueOnce({ path, exists: true, entries: ['01 角色', 'costume.ini'] })
  migoto.openModAssets.mockResolvedValueOnce({ path })

  expect(dir.textContent).toContain(t('migoto.mode.dx12Mods'))
  expect(dir.textContent).toContain(preview)
  expect(migoto.inspectModAssets).not.toHaveBeenCalled()
  expect(migoto.openModAssets).not.toHaveBeenCalled()
  check.click()
  await nextTick()
  expect(open.disabled).toBe(true)
  expect(action(root, 'migoto.panel.openFolder').disabled).toBe(true)
  // 检测缺失时不调打开方法，且目录路径以宿主回执为准。
  missing.resolve({ path, exists: false, entries: [] })
  await vi.waitFor(() => expect(at(dir, '[role="status"]').textContent?.trim()).toBe(t('migoto.assets.missing')))
  expect(dir.textContent).toContain(path)
  expect(migoto.inspectModAssets).toHaveBeenCalledExactlyOnceWith(zzz.gameId, taskId, 'dx12')
  expect(migoto.openModAssets).not.toHaveBeenCalled()

  // 文件管理器能打开不表示目录为空，也不能沿用打开前的“缺失”回执。
  // 页脚快捷键复用目录面板中的同一任务、工作区和在途状态。
  action(root, 'migoto.panel.openFolder').click()
  await vi.waitFor(() => {
    expect(dir.textContent).toContain(path)
    expect(dir.textContent).not.toContain(t('migoto.assets.missing'))
    expect(check.disabled).toBe(false)
  })
  expect(migoto.openModAssets).toHaveBeenCalledExactlyOnceWith(zzz.gameId, taskId, 'dx12')
  expect(migoto.inspectModAssets).toHaveBeenCalledTimes(1)

  // 新建的空目录与后来加入了包的目录必须给出不同结果。
  check.click()
  await vi.waitFor(() => expect(at(dir, '[role="status"]').textContent?.trim()).toBe(t('migoto.assets.empty')))
  check.click()
  await vi.waitFor(() => expect(entries(dir)).toEqual(['01 角色', 'costume.ini']))
  // 只读列表不应导入包、改写配置或把“目录可见”升级为一次可启动检测。
  expect(migoto.mods).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
  expect(gameProfiles.save).not.toHaveBeenCalled()
  expect(gameProfiles.launch).not.toHaveBeenCalled()
  expect(gameProfiles.loaderCheck).not.toHaveBeenCalled()
})

test('同一任务切换模式后仅显示当前目录的检查结果', async () => {
  const { root, migoto } = await mountDirectories(zzz)
  // 保持任务号不变，单独验证切换渲染模式足以使旧回执失效。
  const pending = Promise.withResolvers<ModAssetInspection>()
  const dx11 = '/launcher/data/Game/' + taskId + '/Mod/DX11/Mods'
  const dx12 = '/launcher/data/Game/' + taskId + '/Mod/DX12/Mods'
  migoto.inspectModAssets.mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ path: dx11, exists: true, entries: ['DX11 Texture'] })
  const mode = at<HTMLInputElement>(root, '.mode-picker input[value="dx11"]')
  await vi.waitFor(() => expect(directory(root).textContent).toContain(dx12))
  action(directory(root), 'migoto.assets.check').click()
  mode.click()
  await vi.waitFor(() => expect(directory(root).textContent).toContain(dx11))
  action(directory(root), 'migoto.assets.check').click()
  await vi.waitFor(() => expect(entries(directory(root))).toEqual(['DX11 Texture']))
  // 让旧请求最后返回，检查它不会覆盖已显示的 DX11 列表。
  pending.resolve({ path: dx12, exists: true, entries: ['DX12 Texture'] })
  await nextTick()
  await nextTick()
  expect(entries(directory(root))).toEqual(['DX11 Texture'])
  expect(migoto.inspectModAssets.mock.calls).toEqual([[zzz.gameId, taskId, 'dx12'], [zzz.gameId, taskId, 'dx11']])
})

test('切换导入器和安装任务后不回放旧目录回执，只显示当前工作区的资源', async () => {
  const { root, select, migoto } = await mountDirectories(zzz, wwmi)
  // 三个在途请求分别属于旧游戏、另一款游戏和重装后的任务。
  const oldCheck = Promise.withResolvers<ModAssetInspection>()
  const oldOpen = Promise.withResolvers<IpcFailure>()
  const currentCheck = Promise.withResolvers<ModAssetInspection>()
  migoto.inspectModAssets.mockReturnValueOnce(oldCheck.promise).mockReturnValueOnce(currentCheck.promise)
  migoto.openModAssets.mockReturnValueOnce(oldOpen.promise)

  action(root, 'migoto.assets.check').click()
  await setValue(select, wwmi.id, 'change')
  const common = await vi.waitFor(() => directory(root))
  const commonPath = `/launcher/data/Game/${wwmi.taskId}/Mod/DX11/Mods`
  expect(common.textContent).toContain(t('migoto.assets.dx11Folder'))
  expect(common.textContent).toContain(commonPath)
  // 只有 DX11 能力时不能切换到未登记的 DX12 模式。
  await vi.waitFor(() => expect(at<HTMLInputElement>(root, 'input[type="radio"][value="dx12"]').disabled).toBe(true))
  const open = action(common, 'migoto.assets.open')
  await vi.waitFor(() => expect(open.disabled).toBe(false))
  open.click()
  expect(migoto.openModAssets).toHaveBeenCalledExactlyOnceWith(wwmi.gameId, wwmi.taskId, 'dx11')

  // 同一游戏重装后仍有相同导入器 ID，仅按导入器名缓存会混入旧任务结果。
  const newTask = '9007199254740994'
  const currentPath = `/launcher/data/Game/${newTask}/Mod/DX12/Mods`
  migoto.read.mockResolvedValue({ ...snapshot, importers: [{ ...zzz, taskId: newTask }, wwmi] })
  await setValue(select, zzz.id, 'change')
  const check = await vi.waitFor(() => {
    expect(directory(root).textContent).toContain(currentPath)
    const button = action(root, 'migoto.assets.check')
    expect(button.disabled).toBe(false)
    return button
  })
  check.click()
  expect(migoto.inspectModAssets.mock.calls).toEqual([[zzz.gameId, taskId, 'dx12'], [zzz.gameId, newTask, 'dx12']])

  // 旧检查和旧打开分别在新检查未完成时返回；都不能解锁按钮、替换路径或提示失败。
  oldCheck.resolve({ path: '/outdated/Mod/DX12/Mods', exists: true, entries: ['旧条目'] })
  oldOpen.resolve(failure)
  await nextTick()
  await nextTick()
  // 错误恢复也属于原请求；一条晚到失败不能覆盖仍在等待的新结果。
  expect(check.disabled).toBe(true)
  expect(entries(directory(root))).toEqual([])
  currentCheck.resolve({ path: currentPath, exists: true, entries: ['新条目'] })
  await vi.waitFor(() => expect(entries(directory(root))).toEqual(['新条目']))
  expect(root.textContent).not.toContain('/outdated/Mod/DX12/Mods')
  expect(document.body.textContent).not.toContain(failure.operationId)
})

test('没有安装任务时不能打开占位路径，已安装的普通导入器只检查所选模式', async () => {
  const { root, select, migoto } = await mountDirectories({ ...wwmi, taskId: undefined }, gimi)
  const dir = directory(root)
  expect(dir.textContent).toContain(t('migoto.assets.noTask'))
  expect(dir.textContent).not.toContain('/Game/')
  // 无安装代次不能打开一个恰好同名的磁盘目录。
  for (const key of ['migoto.assets.check', 'migoto.assets.open']) {
    const button = action(dir, key)
    expect(button.disabled).toBe(true)
    button.click()
  }
  expect(migoto.openModAssets).not.toHaveBeenCalled()
  expect(migoto.inspectModAssets).not.toHaveBeenCalled()

  // 普通导入器和其他 DX11 模式都只使用该任务的 DX11 目录。
  await setValue(select, gimi.id, 'change')
  await vi.waitFor(() => expect(root.textContent).toContain(`/launcher/data/Game/${taskId}/Mod/DX11/Mods`))
  const path = '/launcher/data/Game/' + taskId + '/Mod/DX11/Mods'
  migoto.inspectModAssets.mockResolvedValueOnce({ path, exists: true, entries: [] })
  const check = action(root, 'migoto.assets.check')
  await vi.waitFor(() => expect(check.disabled).toBe(false))
  check.click()
  expect(migoto.inspectModAssets).toHaveBeenCalledExactlyOnceWith(gimi.gameId, taskId, 'dx11')
})

// 系统打开失败则必须重试打开，而非重新扫描。
test.each([
  ['check', failure, 'migoto.assets.checkFailed'],
  ['open', failure, 'migoto.assets.openFailed'],
] as const)('目录操作失败可重试原操作且保留诊断编号（%s）', async (operation, reply, key) => {
  const { root, migoto } = await mountDirectories(wwmi)
  const path = `/launcher/data/Game/${wwmi.taskId}/Mod/DX11/Mods`
  migoto.inspectModAssets.mockResolvedValue({ path, exists: true, entries: ['恢复后条目'] })
  migoto.openModAssets.mockResolvedValue({ path })
  const perform = operation === 'check' ? migoto.inspectModAssets : migoto.openModAssets
  perform.mockResolvedValueOnce(reply)

  action(root, `migoto.assets.${operation}`).click()
  const notice = await vi.waitFor(() => at(document.body, '.el-notification.app-feedback'))
  expectFailure(notice, key)
  expect(root.textContent).not.toContain(t('migoto.assets.empty'))
  // 重试沿用原任务和操作，恢复后共享通知应自行关闭。
  action(notice, 'settings.retry').click()
  await vi.waitFor(() => expect(document.body.contains(notice)).toBe(false))
  expect(perform.mock.calls).toEqual([[wwmi.gameId, wwmi.taskId, 'dx11'], [wwmi.gameId, wwmi.taskId, 'dx11']])
  expect(operation === 'check' ? migoto.openModAssets : migoto.inspectModAssets).not.toHaveBeenCalled()
  expect(directory(root).textContent).toContain(operation === 'check' ? '恢复后条目' : path)
})

test('游戏本体冲突撤下先前结果，打开失败不会创建成功回执或提供重试', async () => {
  const { root, migoto } = await mountDirectories(wwmi)
  const dir = directory(root)
  const conflict = { ...failure, errorCode: 'MOD_WORKSPACE_BODY_CONFLICT' }
  migoto.inspectModAssets.mockResolvedValueOnce({ path: '/canonical/Mod/DX11/Mods', exists: true, entries: ['先前条目'] })
  migoto.openModAssets.mockResolvedValueOnce(conflict)
  action(dir, 'migoto.assets.check').click()
  await vi.waitFor(() => expect(entries(dir)).toEqual(['先前条目']))

  action(dir, 'migoto.assets.open').click()
  const notice = await vi.waitFor(() => at(document.body, '.el-notification.app-feedback'))
  expectFailure(notice, 'migoto.workspace.bodyConflict')
  expect(notice.textContent).not.toContain(t('settings.retry'))
  expect(dir.querySelector('[role="status"]')).toBeNull()
  expect(dir.textContent).not.toContain('/canonical/Mod/DX11/Mods')
  expect(entries(dir)).toEqual([])
  expect(migoto.openModAssets).toHaveBeenCalledExactlyOnceWith(wwmi.gameId, wwmi.taskId, 'dx11')
})
