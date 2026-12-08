import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { parseProfile, profileDefaults } from '@/features/games/profile'
import type { MigotoCheckResult } from '@/features/mods/migoto'
import { guidedGame, importedDirectory, installed, installStatus } from '../games/fixtures'
import { projectBunny, wwmi, wwmiDx12 } from '../migoto/fixtures'
import { atlas, button, diagnosticId, element, game, gameDirectory, importer, localReady, localRows, loose, mountMods, notifications, sectionTab, select, snapshot, t, taskId, workspaceHost, zebra } from './workspace'

const path = '/mods?tab=settings'
const preferenceKey = 'ssmt4.mod-preferences.v1'

// 对话框出现时宿主回执可能仍在途，不能在确认按钮禁用时模拟提交。
async function confirmEnable(root: ParentNode) {
  const dialog = await vi.waitFor(() => element<HTMLDialogElement>(root, 'dialog[open]'))
  const confirm = button(dialog, 'migoto.mode.enable')
  await vi.waitFor(() => expect(confirm.disabled).toBe(false))
  confirm.click()
}

test('读取已保存的偏好；修改列表显示、导入行为与批量确认，随后恢复默认值', async () => {
  // 预置旧设置验证挂载后的真正读取；退出后不把存储留给下一条用例。
  const previous = localStorage.getItem(preferenceKey)
  onTestFinished(() => {
    if (previous === null) localStorage.removeItem(preferenceKey)
    else localStorage.setItem(preferenceKey, previous)
  })
  const savedPreferences = JSON.stringify({ defaultFilter: 'enabled' })
  localStorage.setItem(preferenceKey, savedPreferences)
  const host = workspaceHost()
  const { root } = await mountMods(host, path)
  let panel = element(root, '.mod-settings-panel')
  await nextTick()
  const filter = element<HTMLSelectElement>(panel, 'select[id$="-default-filter"]')
  expect(filter.value).toBe('enabled')
  // 过滤与排序是独立偏好，切回列表时两项都必须生效。
  await select(filter, 'disabled')
  await select(element<HTMLSelectElement>(panel, 'select[id$="-local-sort"]'), 'name')
  // 三项是独立的列表行为，不能因更新其中一项而覆盖其他设置。
  for (const key of ['showModDetails', 'autoEnableOnImport', 'confirmBatchDisable']) {
    const control = element<HTMLInputElement>(panel, `input[id$="-${key}"]`)
    expect(control.checked).toBe(true)
    control.click()
    await nextTick()
    expect(control.checked).toBe(false)
  }
  // 等最后一笔实际落盘；Vue 的刷新不会等待逐笔排队的保存。
  await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(preferenceKey)!)).toMatchObject({
    defaultFilter: 'disabled', localSort: 'name', showModDetails: false,
    autoEnableOnImport: false, confirmBatchDisable: false,
  }))

  // 从设置切回真实列表，确认不是仅更新了表单当前的显示值。
  sectionTab(root, 'local').click()
  await vi.waitFor(() => expect(root.querySelector('.local-mods')).not.toBeNull())
  const local = await localReady(root)
  expect(localRows(local)).toEqual([atlas.name])
  button(local, 'mods.local.filter.all').click()
  // 清除过滤后才能区分按名称和按状态排序。
  await nextTick()
  expect(localRows(local)).toEqual([atlas.name, loose.name, zebra.name])
  expect(local.textContent).not.toContain(zebra.author)
  button(local, 'mods.local.importMod').click()
  expect(host.migoto.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'import', enabled: false })
  await localReady(root)
  // 配置关闭的是批量禁用确认，不是危险的卸载确认。
  element<HTMLInputElement>(local, `input[aria-label="${zebra.name}"]`).click()
  await nextTick()
  button(local, 'mods.local.disableSelected').click()
  expect(host.migoto.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'disable', ids: [zebra.id] })
  expect(element<HTMLDialogElement>(root, 'dialog').open).toBe(false)

  // 改动跨分区保留；恢复默认只发一条通知，不在面板留成功提示。
  sectionTab(root, 'settings').click()
  await vi.waitFor(() => expect(root.querySelector('.mod-settings-panel')).not.toBeNull())
  panel = element(root, '.mod-settings-panel')
  button(panel, 'mods.settings.resetDefaults').click()
  await vi.waitFor(() => expect(notifications(t('mods.settings.resetDone'))).toHaveLength(1))
  // 不通过偏好读取器检查默认值，否则缺失或损坏的存储也会被默认值掩盖。
  const defaults = JSON.parse(localStorage.getItem(preferenceKey)!)
  expect(defaults).toMatchObject({
    defaultFilter: 'all', localSort: 'status', showModDetails: true,
    autoEnableOnImport: true, confirmBatchDisable: true,
  })
  // 恢复后再次编辑，确认重置没有中断后续写入或重复通知。
  await select(element<HTMLSelectElement>(panel, 'select[id$="-default-filter"]'), 'enabled')
  await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(preferenceKey)!)).toMatchObject({ defaultFilter: 'enabled' }))
  expect(panel.querySelector('[role="status"]')).toBeNull()
  expect(notifications(t('mods.settings.resetDone'))).toHaveLength(1)
})

test('Proton 在线时开关只在宿主保存后更新；保存失败保留已提交状态', async () => {
  const host = workspaceHost()
  // 全局开关关闭仍允许保存单游戏选择，但不能暗示游戏已经会加载 Mod。
  host.migoto.read.mockResolvedValue({ ...snapshot, enabled: false })
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { executable: '/games/arcade/client.exe' } } })
  const pending = Promise.withResolvers<{ value: null }>()
  host.gameProfiles.save.mockReturnValueOnce(pending.promise)
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  expect(panel.textContent).toContain(t('mods.settings.globalDisabledHint'))
  const previousReads = host.migoto.read.mock.calls.length
  // 等待保存时界面应保留旧值；IPC 序列化还需保留启动配置其他字段。
  toggle.click()
  expect(toggle.checked).toBe(false)
  expect(host.gameProfiles.save).not.toHaveBeenCalled()
  const dialog = await vi.waitFor(() => element<HTMLDialogElement>(panel, 'dialog[open]'))
  expect(element<HTMLInputElement>(dialog, 'input[value="dx12"]').disabled).toBe(true)
  expect(dialog.textContent).toContain(t('migoto.mode.dx12Unavailable'))
  await confirmEnable(panel)
  await vi.waitFor(() => expect(host.gameProfiles.save).toHaveBeenCalledOnce())
  const [savedGame, json] = host.gameProfiles.save.mock.calls[0]!
  expect(savedGame).toBe(game.id)
  const savedProfile = JSON.parse(json)
  expect(savedProfile.launch).toMatchObject({ executable: '/games/arcade/client.exe', migotoEnabled: true, migotoMode: 'dx11' })
  await nextTick()
  expect(toggle.disabled).toBe(true)
  // 忙碌提示在保存回执前可见，不代表开关已被宿主接受。
  expect(panel.querySelector('.loading-spinner')).not.toBeNull()
  pending.resolve({ value: null })
  // 保存后读一遍部署快照，再把开关交还给用户。
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  expect(toggle.checked).toBe(true)
  expect(host.migoto.read).toHaveBeenCalledTimes(previousReads + 1)
  expect(element(root, '[data-tone="migoto"] .stat-value').textContent).toBe('1')

  // 只读拒绝应保留当前启用状态；已发布但未同步则采用提交的新状态。
  host.gameProfiles.save.mockResolvedValueOnce({ error: '配置写入失败', operationId: diagnosticId, errorCode: 'CONFIG_READ_ONLY' })
    .mockResolvedValueOnce({ error: '未能同步目录', operationId: 'cafe-1-2', errorCode: 'CONFIG_PUBLISHED_UNSYNCED' })
  toggle.click()
  await vi.waitFor(() => expect(notifications(`${t('configSave.readOnly')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  expect(toggle.checked).toBe(true)
  toggle.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(false))
  expect(notifications(`${t('configSave.unsynced')} [诊断 cafe-1-2]`)).toHaveLength(1)
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  expect(element(root, '[data-tone="migoto"] .stat-value').textContent).toBe('0')
})

test('Mod 工作区单游戏禁用部分完成时重读开关和部署，不重新保存', async () => {
  const host = workspaceHost()
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoEnabled: true } } })
  const { root } = await mountMods(host, path)
  const overview = element(root, '.overview-card')
  const toggle = element<HTMLInputElement>(root, '.game-toggle-control input')
  await vi.waitFor(() => expect(toggle.checked && !toggle.disabled).toBe(true))
  // 先冻结写入回执，观察部署与开关均未被乐观更新。
  const save = Promise.withResolvers<{ error: string, errorCode: string, operationId: string }>()
  host.gameProfiles.save.mockReturnValueOnce(save.promise)
  toggle.click()
  await vi.waitFor(() => expect(host.gameProfiles.save).toHaveBeenCalledOnce())
  expect(toggle.checked).toBe(true)
  expect(overview.textContent).toContain(t('mods.sidebar.deployed'))
  // 部分变更后的两个读源分别变化；只重读配置或只重读部署都不能通过。
  host.gameProfiles.read.mockResolvedValue({ value: { launch: { migotoEnabled: false } } })
  host.migoto.read.mockResolvedValue({ ...snapshot, importers: [{ ...importer, deployment: undefined }] })
  save.resolve({ error: 'private /tmp/receipt', errorCode: 'MIGOTO_CLEANUP_PARTIAL', operationId: diagnosticId })

  await vi.waitFor(() => expect(toggle.checked).toBe(false))
  expect(overview.textContent).toContain(t('mods.sidebar.notDeployed'))
  await vi.waitFor(() => expect(notifications(`${t('migoto.cleanup.partial')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(host.gameProfiles.save).toHaveBeenCalledOnce()
})

test.each([
  { mode: 'proton', supported: false, hint: 'game.launch.migotoUnsupported' },
  { mode: 'native', supported: true, hint: 'game.launch.migotoUnavailable' },
])('在线安装在 $mode 模式且导入器可用为 $supported 时仍可能不允许启用', async ({ mode, supported, hint }) => {
  const host = workspaceHost()
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  // 两个条件分别失效：仍用 Proton 但无导入器，以及有导入器但切到原生运行。
  host.gameProfiles.read.mockResolvedValue({ value: { runtime: { mode } } })
  if (!supported) host.migoto.read.mockResolvedValue({ ...snapshot, importers: [] })
  const refresh = button(element(root, '.overview-card'), 'mods.actions.refresh')
  refresh.click()
  await nextTick()
  await vi.waitFor(() => expect(refresh.disabled).toBe(false))
  expect(panel.textContent).toContain(t(hint))
  expect(toggle.disabled).toBe(true)
  toggle.click()
  expect(host.gameProfiles.save).not.toHaveBeenCalled()
})

test.each([
  { name: 'C: 仅关联目录', installed: { ...installed, entryInPrefix: true } as const,
    imported: { ...importedDirectory, jobId: installed.jobId, associated: true, entry: '' },
    enabled: false, hint: 'game.launch.publisherBodyRequired' },
  { name: 'C: 正文可用', installed: { ...installed, entryInPrefix: true } as const,
    imported: { ...importedDirectory, jobId: installed.jobId, associated: true },
    enabled: true, hint: 'game.launch.prefixLauncher.migoto' },
  { name: 'Prefix 启动器', installed: guidedGame.installation, imported: null,
    enabled: true, hint: 'game.launch.prefixLauncher.migoto' },
  { name: 'Prefix 启动器离线', installed: { ...guidedGame.installation, online: false }, imported: null,
    enabled: false, hint: 'game.launch.migotoUnavailable' },
])('官方启动器 Mod 开关根据当前任务的本体状态更新（$name）', async (row) => {
  // 两类安装回执共用同一开关；C: 模式还必须有同任务的正文入口。
  const host = workspaceHost()
  host.downloads.gameStatus.mockResolvedValue({ value: installStatus({ gameId: game.id, installed: row.installed, imported: row.imported }) })
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(panel.textContent).toContain(t(row.hint)))
  expect(toggle.disabled).toBe(!row.enabled)
  // 可用时先确认当前游戏的检测；不可用状态不能发起保存。
  toggle.click()
  if (row.enabled) {
    await confirmEnable(panel)
    await vi.waitFor(() => expect(toggle.checked).toBe(true))
  } else expect(host.gameProfiles.save).not.toHaveBeenCalled()
})

test('快捷开启不接受另一种模式的旧结果，取消不写盘', async () => {
  const host = workspaceHost()
  const zzmi = { ...importer, name: 'ZZMI', dx12: projectBunny }
  host.migoto.read.mockResolvedValue({ ...snapshot, importers: [zzmi] })
  const previous = Promise.withResolvers<{ value: MigotoCheckResult }>()
  host.gameProfiles.migotoCheck
    .mockReturnValueOnce(previous.promise)
    .mockResolvedValueOnce({ value: { ready: false, checks: [
      { id: 'projectbunny', status: 'missing', detail: '/offline/d3d12.dll' },
    ] } })
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  toggle.click()
  const dialog = await vi.waitFor(() => element<HTMLDialogElement>(panel, 'dialog[open]'))
  element<HTMLInputElement>(dialog, 'input[value="dx12"]').click()
  // 先让新模式明确检测失败，再返回旧模式的通过回执。
  await vi.waitFor(() => expect(dialog.textContent).toContain(t('migoto.check.status.missing')))
  previous.resolve({ value: { ready: true, checks: [] } })
  await previous.promise
  await nextTick()
  expect(dialog.textContent).toContain('/offline/d3d12.dll')
  expect(button(dialog, 'migoto.mode.enable').disabled).toBe(true)
  button(dialog, 'game.common.cancel').click()
  await nextTick()
  expect(toggle.checked).toBe(false)
  expect(host.gameProfiles.save).not.toHaveBeenCalled()

  toggle.click()
  const reopened = await vi.waitFor(() => element<HTMLDialogElement>(panel, 'dialog[open]'))
  element<HTMLInputElement>(reopened, 'input[value="dx12"]').click()
  await confirmEnable(panel)
  await vi.waitFor(() => expect(toggle.checked && !toggle.disabled).toBe(true))
  const enabledDx12 = JSON.parse(host.gameProfiles.save.mock.lastCall![1])
  expect(enabledDx12.launch).toMatchObject({ migotoMode: 'dx12', migotoEnabled: true })
  // 关闭后重新选择的是导入器，不能复用上一次确认的 DX12 模式。
  toggle.click()
  await vi.waitFor(() => expect(toggle.checked || toggle.disabled).toBe(false))
  toggle.click()
  const reselect = await vi.waitFor(() => element<HTMLDialogElement>(panel, 'dialog[open]'))
  const dx11 = element<HTMLInputElement>(reselect, 'input[value="dx11"]')
  expect(dx11.labels?.[0]?.textContent).toContain('ZZMI · DX11')
  dx11.click()
  await confirmEnable(panel)
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  const enabledDx11 = JSON.parse(host.gameProfiles.save.mock.lastCall![1])
  expect(enabledDx11.launch).toMatchObject({ migotoMode: 'dx11', migotoEnabled: true })
})

test('工作区仅在原版 WWMI-DX12 依赖就绪后启用并保存独立模式', async () => {
  const host = workspaceHost()
  const gameId = wwmi.gameId, gameName = 'Wuthering Waves'
  const defaults = profileDefaults(gameId, gameName)
  // 工作区初始装载的是鸣潮自己的任务，不能把原版套到通用测试游戏上。
  host.gameResources.list.mockResolvedValue([{ ...game, id: gameId, name: gameName }])
  host.homeGames.mockResolvedValue({ ids: [gameId], selected: gameId })
  host.migoto.read.mockResolvedValue({ ...snapshot, importers: [{ ...wwmi, wwmiDx12, taskId }] })
  host.downloads.gameStatus.mockResolvedValue({ value: installStatus({ gameId, installed: { ...installed, jobId: taskId } }) })
  const stored = { launch: { migotoMode: 'dx12', args: '--keep-wwmi' } }
  host.gameProfiles.read.mockResolvedValue({ value: stored })
  // 其他原版依赖均已就绪，单独缺少 ReShade 也足以阻止启用。
  host.gameProfiles.migotoCheck.mockResolvedValueOnce({ value: { ready: false, checks: [
    { id: 'wwmiDx12', status: 'verified' }, { id: 'reshade', status: 'missing' }, { id: 'wwmi', status: 'verified' },
  ] } })
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  toggle.click()
  const dialog = await vi.waitFor(() => element<HTMLDialogElement>(panel, 'dialog[open]'))
  const legacy = element<HTMLInputElement>(dialog, 'input[value="dx12"]')
  expect(legacy.checked && legacy.disabled).toBe(true)
  expect(host.gameProfiles.migotoCheck).not.toHaveBeenCalled()

  element<HTMLInputElement>(dialog, 'input[value="wwmi-dx12"]').click()
  await vi.waitFor(() => expect(dialog.textContent).toContain(t('migoto.check.item.reshade')))
  expect(button(dialog, 'migoto.mode.enable').disabled).toBe(true)
  expect(host.gameProfiles.save).not.toHaveBeenCalled()
  // 重试须检查同一游戏和所选原版；不能用默认 DX11 的成功结果启用。
  button(dialog, 'migoto.check.recheck').click()
  await confirmEnable(panel)
  expect(host.gameProfiles.migotoCheck.mock.calls.map(([id, json]) => [id, parseProfile(json, defaults).launch.migotoMode]))
    .toEqual([[gameId, wwmiDx12.package], [gameId, wwmiDx12.package]])
  await vi.waitFor(() => expect(toggle.checked && !toggle.disabled).toBe(true))
  expect(panel.textContent).toContain('WWMI-DX12 · DX12')
  const [savedGame, payload] = host.gameProfiles.save.mock.lastCall!
  expect(savedGame).toBe(gameId)
  expect(parseProfile(payload, defaults).launch).toMatchObject({ ...stored.launch, migotoMode: wwmiDx12.package, migotoEnabled: true })
})

test('设置显示受管目录，下载与导入器管理跳转到不同设置分区', async () => {
  const { root, router } = await mountMods(workspaceHost(), path)
  const panel = element(root, '.mod-settings-panel')
  // 安装任务提供两个不同的真实目录，不能在界面固定成同一路径。
  await vi.waitFor(() => expect(panel.textContent).toContain(gameDirectory + '/ShaderFixes'))
  expect([...panel.querySelectorAll('code')].map(code => code.textContent)).toEqual([
    gameDirectory + '/Mod', gameDirectory + '/ShaderFixes',
  ])
  // 两个链接都走真实路由；不是窗口直接打开设置首页。
  const downloads = element<HTMLAnchorElement>(panel, 'a[href="/settings?section=download-config"]')
  const manager = element<HTMLAnchorElement>(panel, 'a[href="/settings?section=3dmigoto"]')
  downloads.click()
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/settings?section=download-config'))
  manager.click()
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/settings?section=3dmigoto'))
})
