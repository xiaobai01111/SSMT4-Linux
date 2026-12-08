import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import GameSettingsDialog from '../../../src/components/games/profile/GameSettingsDialog.vue'
import type { IpcFailure } from '../../../src/desktop/bridge'
import type { MigotoCheckResult } from '@/features/mods/migoto'
import { parseProfile, profileDefaults, profileKey } from '../../../src/features/games/profile'
import { mountSurface } from '../support/mount'
import { button, enter, field, installed, installStatus, notice, resource, t } from './fixtures'
import { projectBunny, wwmi, wwmiDx12, zzmidx12 } from '../migoto/fixtures'

const game = { ...resource(), hasBackground: true }
const picture = 'data:image/png;base64,YQ=='
// 用两份不同的图片数据区分草稿与登记资源，不依赖网络或本地文件。
const replacement = 'data:image/png;base64,Yg=='

test('编辑器肖像从草稿回退到登记资源，日志入口报告宿主拒绝', async () => {
  const profile = profileDefaults(game.id, game.name)
  profile.info.cover = picture
  profile.info.icon = picture
  const read = vi.fn(async () => ({ value: profile }))
  const openViewer = vi.fn(async () => null)
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game, status: installStatus({ installed }), initialSection: 'info',
      readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: { read }, gameResources: { artwork: async () => replacement } },
      ssmt4Diagnostics: { openViewer } },
  })
  const dialog = root.querySelector('dialog')!
  expect(dialog.open).toBe(true)
  // 版本依据实际安装登记，与用于导出的配置名无关。
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  expect(root.querySelector('.portrait small')?.textContent).toContain(installed.version)
  // 编辑器肖像优先显示草稿的外观，失败时恢复到登记资源。
  for (const selector of ['.portrait .art', '.portrait .icon']) {
    const img = root.querySelector(selector)!
    expect(img.getAttribute('src')).toBe(picture)
    img.dispatchEvent(new Event('error'))
    await vi.waitFor(() => expect(root.querySelector(selector)?.getAttribute('src')).toBe(replacement))
  }
  // 日志快捷键走桌面诊断桥；拒绝打开必须有用户可见的解释。
  button(root, 'settings.logs.openViewer').click()
  await notice(t('settings.logs.viewerOpenFailed'))
  expect(openViewer).toHaveBeenCalledOnce()
})

test('修改真实草稿；保存等待期间不可关闭，失败保留修改，成功同步', async () => {
  const target = resource()
  const read = vi.fn(async () => ({ value: profileDefaults(target.id, target.name) }))
  const save = vi.fn<(id: string, payload: string) => Promise<IpcFailure | { value: null }>>()
  const closed = vi.fn()
  // 宿主的错误回执自带诊断号，网页仅为真正保存成功的操作写日志。
  const write = vi.fn<NonNullable<Window['ssmt4Logging']>['write']>().mockResolvedValue(undefined)
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: target, status: installStatus({ installed }), initialSection: 'info',
      readError: '', reading: false, refresh: vi.fn(), onClosed: closed },
    globals: { ssmt4Desktop: { gameProfiles: { read, save } }, ssmt4Logging: { write } },
  })
  const dialog = root.querySelector('dialog')!
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  // 工作区名称和磁盘标识独立，草稿名称应立即出现在肖像而不提前写盘。
  await enter(field(root, 'game.info.displayName'), 'Atlas Edited')
  expect(root.querySelector('.portrait h2')?.textContent).toBe('Atlas Edited')
  expect(save).not.toHaveBeenCalled()
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  const pending = Promise.withResolvers<IpcFailure>()
  save.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({ value: null })
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(button(root, 'game.common.close').disabled).toBe(true))
  // 保存按钮自身和页头关闭键都应锁定，防止在单次写盘期间重复操作。
  expect(button(root, 'game.settings.saving').disabled).toBe(true)
  const cancel = new Event('cancel', { cancelable: true })
  dialog.dispatchEvent(cancel)
  expect(cancel.defaultPrevented).toBe(true)
  expect(write).not.toHaveBeenCalled()
  // 该取消事件是 Escape 的原生入口；拒绝保存后才恢复可关闭状态。
  const operationId = 'aa2c81ec-c245-49cb-bd11-132a976c9704'
  pending.resolve({ error: '测试：配置文件不可写', operationId, errorCode: 'CONFIG_READ_ONLY' })
  await notice(`${t('configSave.readOnly')} [诊断 ${operationId}]`)
  expect(dialog.open).toBe(true)
  expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Atlas Edited')
  // 保存失败既保留当前编辑，也绝不能把它标记为同步。
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  expect(write).not.toHaveBeenCalled()

  // 只有第二次成功的回执前移已同步的快照；它不自动关闭编辑器。
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(dialog.querySelector('.el-message')?.textContent).toContain(t('game.profile.saved')))
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized'))
  expect(write).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    level: 'INFO', module: 'ui', event: 'game.profile.saved', message: '游戏配置已保存。',
  }))
  expect(JSON.stringify(write.mock.calls)).not.toContain('Atlas Edited')
  const [id, payload] = save.mock.lastCall!
  expect(id).toBe(target.id)
  expect(JSON.parse(payload)).toMatchObject({ info: { configName: target.id, displayName: 'Atlas Edited' } })
  // 完成回执不是退出动作，显式关闭后才向调用方发出事件。
  expect(dialog.open).toBe(true)
  button(root, 'game.common.close').click()
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(closed).toHaveBeenCalledOnce()
})

test.each([
  ['METADATA_SAVE_UNPROTECTED', 'configSave.unprotected'],
  ['CONFIG_PUBLISHED_UNSYNCED', 'configSave.unsynced'],
])('桌面游戏配置收到 %s 时显示已写入的警告而非保存成功', async (errorCode, warningKey) => {
  const operationId = 'aa2c81ec-c245-49cb-bd11-132a976c9704'
  const read = vi.fn(async () => ({ value: profileDefaults(game.id, game.name) }))
  // 写入已生效但未确认持久化或保护，快照可同步而不能发普通成功提示。
  const save = vi.fn().mockResolvedValue({ errorCode, error: '宿主诊断', operationId })
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game, status: null, initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: { read, save } } },
  })
  await vi.waitFor(() => expect(field(root, 'game.info.displayName')).not.toBeNull())
  await enter(field(root, 'game.info.displayName'), 'Atlas Edited')
  button(root, 'game.settings.save').click()
  await notice(`${t(warningKey)} [诊断 ${operationId}]`)
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized'))
  expect(root.querySelector('.el-message')).toBeNull()
  expect(save).toHaveBeenCalledOnce()
})

test('单游戏禁用失败保留草稿；部分清理只重读已保存设置', async () => {
  const profile = profileDefaults(game.id, game.name)
  profile.launch.migotoEnabled = true
  const read = vi.fn().mockResolvedValue({ value: profile })
  const save = vi.fn<(id: string, payload: string) => Promise<IpcFailure | { value: null }>>()
    .mockResolvedValueOnce({ value: null })
    .mockResolvedValueOnce({ error: '/private/receipt', errorCode: 'MIGOTO_DEPLOYMENT_KEPT', operationId: 'a-2-3' })
    .mockResolvedValueOnce({ error: '/private/receipt', errorCode: 'MIGOTO_CLEANUP_PARTIAL', operationId: 'b-2-3' })
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game, status: installStatus({ installed }), initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: {
      read, save, paths: vi.fn().mockResolvedValue({ value: { executable: '', cwd: '' } }),
      preview: vi.fn().mockResolvedValue({ value: { command: '' } }),
    } } },
  })
  // 先建立自己的已保存基线，再让后续失败处理区分磁盘值与草稿。
  const name = await vi.waitFor(() => field<HTMLInputElement>(root, 'game.info.displayName'))
  await enter(name, 'Saved name')
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(root.querySelector('.el-message')?.textContent).toContain(t('game.profile.saved')))

  await enter(name, 'Pending name')
  const launchTab = [...root.querySelectorAll<HTMLButtonElement>('.editor-rail nav button')]
    .find(tab => tab.textContent?.endsWith(t('game.settings.launchTab')))!
  launchTab.click()
  await nextTick()
  const toggle = root.querySelector<HTMLInputElement>('input[aria-describedby][type="checkbox"]')!
  expect(toggle.checked).toBe(true)
  toggle.click()
  button(root, 'game.settings.save').click()
  // 原部署未动时不应复读覆盖草稿；随后另一次提交才模拟部分清理。
  expect((await notice('未改动部署文件')).textContent).toContain('[诊断 a-2-3]')
  expect(read).toHaveBeenCalledOnce()
  expect(toggle.checked).toBe(false)
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  await vi.waitFor(() => expect(root.querySelector('.el-message')).toBeNull())

  // 部分提交只反映实际读回的开关，其他编辑仍是未提交草稿。
  read.mockResolvedValueOnce({ error: '/private/read', operationId: 'c-2-3' })
    .mockResolvedValueOnce({ value: { launch: { migotoEnabled: false }, info: { displayName: 'Saved name' } } })
  button(root, 'game.settings.save').click()
  const stale = await notice('无法刷新状态')
  expect(stale.textContent).toContain('[诊断 b-2-3]')
  expect(button(root, 'game.settings.save').disabled).toBe(true)
  // 重试按钮只查询状态，不应再次触发可能破坏部署的保存。
  button(stale, 'migoto.cleanup.refresh').click()
  const warning = await notice('已保存的单游戏 3DMigoto 设置：关闭')
  expect(warning.textContent).toContain('部分变更可能已经生效')
  expect(warning.textContent).toContain('[诊断 b-2-3]')
  expect(warning.textContent).not.toContain('/private/receipt')
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  expect(root.querySelector('.portrait h2')?.textContent).toBe('Pending name')
  expect(toggle.checked).toBe(false)
  expect(root.querySelector('.el-message')).toBeNull()
  expect(save).toHaveBeenCalledTimes(3)
  expect(read.mock.calls).toEqual([[game.id], [game.id], [game.id]])
})

test('读取失败时不可编辑或保存；通过实际通知重试恢复草稿', async () => {
  const read = vi.fn().mockResolvedValueOnce({ error: 'private profile failure' }).mockResolvedValue({ value: {
    info: { displayName: 'Atlas from disk' },
  } })
  const save = vi.fn()
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: resource(), status: null, initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: { read, save } } },
  })
  const error = await notice(t('game.profile.desktopReadFailed'))
  // 通知对用户保留重试入口，但不显示宿主读盘的私有错误。
  // 防止默认草稿覆盖未读出的已有配置。
  expect(error.textContent).not.toContain('private profile failure')
  expect(root.querySelector('.editor-content input')).toBeNull()
  expect(root.querySelector('.editor-footer button.btn-primary')).toBeNull()
  // 重试必须通过反馈的操作入口触发，而不是重新挂载以掩盖失败。
  button(error, 'game.common.retry').click()
  await vi.waitFor(() => expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Atlas from disk'))
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized'))
  expect(save).not.toHaveBeenCalled()
})

test('未选择游戏时确认保存只写入网页预览配置', async () => {
  const key = profileKey()
  const previous = localStorage.getItem(key)
  // 保留同一测试进程已有的存储，仅隔离当前预览配置。
  localStorage.removeItem(key)
  onTestFinished(() => {
    if (previous === null) localStorage.removeItem(key)
    else localStorage.setItem(key, previous)
  })
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { status: null, initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
  })
  expect(root.querySelector('.portrait h2')?.textContent).toBe(t('game.settings.noGameSelected'))
  await enter(field(root, 'game.info.displayName'), 'Browser Preview')
  // 没有游戏 ID 时也可以编辑，但只在确认保存之后写入预览键。
  expect(localStorage.getItem(key)).toBeNull()
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  // 同步标记只表示编辑器状态，另读真实存储才能确认已写入预览键。
  const persisted = JSON.parse(localStorage.getItem(key)!)
  expect(persisted).toMatchObject({ info: { displayName: 'Browser Preview', configName: '' } })
})

test.each(['dx12', 'zzmidx12', 'wwmi-dx12'] as const)('游戏编辑器检测完整草稿；取消不改开关，确认后仍需保存（%s）', async mode => {
  const original = mode === 'wwmi-dx12'
  // 原版和适配器模式需要不同的资源声明，不能用通用模式的成功回执充当检测。
  const target = original ? resource(wwmi.gameId, 'Wuthering Waves') : resource('zenless-zone-zero', 'Zenless Zone Zero')
  const defaults = profileDefaults(target.id, target.name)
  const read = vi.fn().mockResolvedValue({ value: { info: { displayName: 'Atlas from disk' } } })
  const save = vi.fn<(id: string, payload: string) => Promise<{ value: null }>>().mockResolvedValue({ value: null })
  // DX11 已就绪不能提前确认后来选择的 DX12 导入器。
  const selectedReady = Promise.withResolvers<{ value: MigotoCheckResult }>()
  const migotoCheck = vi.fn<(id: string, payload: string) => Promise<{ value: MigotoCheckResult }>>()
    .mockImplementation(async (_, payload) => parseProfile(payload, defaults).launch.migotoMode === mode
      ? selectedReady.promise : { value: { ready: true, checks: [] } })
  const migoto = { read: vi.fn().mockResolvedValue({ importers: [{
    gameId: target.id, taskId: installed.jobId, ...(original ? { name: wwmi.name, dx12Status: wwmi.dx12Status, wwmiDx12 }
      : { name: 'ZZMI', dx12: mode === 'zzmidx12' ? { ...projectBunny, adapter: zzmidx12 } : projectBunny }),
  }] }) }
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: target, status: installStatus({ gameId: target.id, installed }), initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { migoto, gameProfiles: { read, save, migotoCheck,
      paths: vi.fn().mockResolvedValue({ value: { executable: '', cwd: '' } }),
      preview: vi.fn().mockResolvedValue({ value: { command: '' } }),
    } } },
  })

  const name = await vi.waitFor(() => field(root, 'game.info.displayName'))
  // 刻意让显示名与磁盘不同，以证明宿主收到的是编辑中的快照。
  await enter(name, 'Atlas draft')
  const launchTab = [...root.querySelectorAll<HTMLButtonElement>('.editor-rail nav button')]
    .find(tab => tab.textContent?.endsWith(t('game.settings.launchTab')))!
  launchTab.click()
  const toggle = await vi.waitFor(() => {
    const el = root.querySelector<HTMLInputElement>('input[aria-describedby][type="checkbox"]')!
    expect(el.disabled).toBe(false)
    return el
  })
  // 检测的是编辑中的完整草稿，不是磁盘上只有旧名称的配置。
  toggle.click()
  await nextTick()
  const first = root.querySelectorAll('dialog')[1]!
  expect(first.open).toBe(true)
  expect(toggle.checked).toBe(false)
  const [id, payload] = migotoCheck.mock.calls[0]!
  expect(id).toBe(target.id)
  expect(parseProfile(payload, defaults)).toMatchObject({
    info: { displayName: 'Atlas draft' }, launch: { migotoEnabled: true, migotoMode: 'dx11' }, runtime: { mode: 'proton' },
  })
  // 取消内层选择后保留外层编辑器，既不更改开关也不写盘。
  first.dispatchEvent(new Event('cancel', { cancelable: true }))
  await nextTick()
  expect(root.querySelector('dialog')?.open).toBe(true)
  expect(first.open).toBe(false)
  expect(toggle.checked).toBe(false)
  expect(save).not.toHaveBeenCalled()

  toggle.click()
  await nextTick()
  const dialog = root.querySelectorAll('dialog')[1]!
  expect(dialog.textContent).toContain(original ? 'WWMI · DX11' : 'ZZMI · DX11')
  expect(dialog.textContent).toContain(original ? 'WWMI-DX12 · DX12' : 'ProjectBunny · DX12')
  const adapterChoice = dialog.querySelector<HTMLInputElement>('input[value="zzmidx12"]')
  if (mode === 'zzmidx12') expect(adapterChoice?.labels?.[0]?.textContent).toContain('ZZMIDX12 · DX12')
  else expect(adapterChoice).toBeNull()
  // 原版可启动并不改变旧 DX12 选项指向的 RT 登记，也不引入 ProjectBunny。
  if (original) {
    expect(dialog.querySelector<HTMLInputElement>('input[value="dx12"]')?.disabled).toBe(true)
    expect(dialog.textContent).not.toContain('ProjectBunny')
  }
  dialog.querySelector<HTMLInputElement>(`input[value="${mode}"]`)!.click()
  const confirm = button(dialog, 'migoto.mode.enable')
  await vi.waitFor(() => expect(dialog.textContent).toContain(t('migoto.check.pending')))
  expect(confirm.disabled).toBe(true)
  expect(parseProfile(migotoCheck.mock.lastCall![1], defaults).launch.migotoMode).toBe(mode)
  const check = original ? { id: 'wwmiDx12', detail: `/data/3DMigoto/packages/wwmi-dx12/${wwmiDx12.version}/files` }
    : { id: 'projectbunny', detail: '/mods/d3d12.dll' }
  selectedReady.resolve({ value: { ready: true, checks: [{ ...check, status: 'verified' }] } })
  await vi.waitFor(() => expect(dialog.textContent).toContain(check.detail))
  expect(confirm.disabled).toBe(false)
  confirm.click()
  // 确认导入器只改变草稿，仍由外层保存按钮提交。
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  expect(save).not.toHaveBeenCalled()
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  expect(parseProfile(save.mock.lastCall![1], defaults)).toMatchObject({
    info: { displayName: 'Atlas draft' }, launch: { migotoEnabled: true, migotoMode: mode },
  })

  const checked = migotoCheck.mock.calls.length
  toggle.click()
  await nextTick()
  expect(toggle.checked).toBe(false)
  toggle.click()
  await vi.waitFor(() => expect(migotoCheck).toHaveBeenCalledTimes(checked + 1))
  const reopened = root.querySelectorAll('dialog')[1]!
  expect(reopened.querySelector<HTMLInputElement>(`input[value="${mode}"]`)?.checked).toBe(true)
  expect(parseProfile(migotoCheck.mock.lastCall![1], defaults).launch).toMatchObject({ migotoEnabled: true, migotoMode: mode })
  button(reopened, 'game.common.cancel').click()
  expect(toggle.checked).toBe(false)
  expect(save).toHaveBeenCalledOnce()
})
