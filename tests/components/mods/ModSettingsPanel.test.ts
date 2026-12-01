import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { guidedGame, importedDirectory, installed, installStatus } from '../games/fixtures'
import { atlas, button, diagnosticId, element, game, gameDirectory, localReady, localRows, loose, mountMods, notifications, sectionTab, select, snapshot, t, taskId, workspaceHost, zebra } from './workspace'

const path = '/mods?tab=settings'
const preferenceKey = 'ssmt4.mod-preferences.v1'

test('读取已保存的偏好；修改列表显示、导入行为与批量确认，随后恢复默认值', async () => {
  // 预置旧设置验证挂载后的真正读取；退出后不把存储留给下一条用例。
  localStorage.setItem(preferenceKey, JSON.stringify({ defaultFilter: 'enabled' }))
  onTestFinished(() => localStorage.removeItem(preferenceKey))
  const host = workspaceHost()
  const { root } = await mountMods(host, path)
  let panel = element(root, '.mod-settings-panel')
  await nextTick()
  const filter = element<HTMLSelectElement>(panel, 'select[id$="-default-filter"]')
  expect(filter.value).toBe('enabled')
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
  expect(JSON.parse(localStorage.getItem(preferenceKey)!)).toMatchObject({
    defaultFilter: 'all', localSort: 'status', showModDetails: true,
    autoEnableOnImport: true, confirmBatchDisable: true,
  })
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
  const [savedGame, json] = host.gameProfiles.save.mock.calls[0]!
  expect(savedGame).toBe(game.id)
  expect(JSON.parse(json).launch).toMatchObject({ executable: '/games/arcade/client.exe', migotoEnabled: true })
  await nextTick()
  expect(toggle.disabled).toBe(true)
  expect(panel.querySelector('.loading-spinner')).not.toBeNull()
  pending.resolve({ value: null })
  // 保存后读一遍部署快照，再把开关交还给用户。
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  expect(toggle.checked).toBe(true)
  expect(host.migoto.read).toHaveBeenCalledTimes(previousReads + 1)
  expect(element(root, '[data-tone="migoto"] .stat-value').textContent).toBe('1')

  // 禁用失败应保留当前启用状态，直到相同操作得到成功回执。
  host.gameProfiles.save.mockResolvedValueOnce({ error: '配置写入失败', operationId: diagnosticId })
  toggle.click()
  await vi.waitFor(() => expect(notifications(`${t('game.profile.desktopSaveFailed')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  expect(toggle.checked).toBe(true)
  toggle.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(false))
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  expect(element(root, '[data-tone="migoto"] .stat-value').textContent).toBe('0')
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
  const host = workspaceHost()
  host.downloads.gameStatus.mockResolvedValue({ value: installStatus({ gameId: game.id, installed: row.installed, imported: row.imported }) })
  const { root } = await mountMods(host, path)
  const panel = element(root, '.mod-settings-panel')
  const toggle = element<HTMLInputElement>(panel, '.game-toggle-control input')
  await vi.waitFor(() => expect(panel.textContent).toContain(t(row.hint)))
  expect(toggle.disabled).toBe(!row.enabled)
  // 从模组页打开开关应直接保存同一游戏；不可用状态不能发起保存。
  toggle.click()
  if (row.enabled) await vi.waitFor(() => expect(toggle.checked).toBe(true))
  else expect(host.gameProfiles.save).not.toHaveBeenCalled()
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
