import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import GameSettingsDialog from '../../../src/components/games/profile/GameSettingsDialog.vue'
import type { IpcFailure } from '../../../src/desktop/bridge'
import { profileDefaults, profileKey } from '../../../src/features/games/profile'
import { mountSurface } from '../support/mount'
import { button, enter, field, installed, installStatus, notice, resource, saveProfileDraft, t } from './fixtures'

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
  const save = vi.fn(saveProfileDraft)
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
  save.mockReturnValueOnce(pending.promise)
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
  expect(JSON.parse(payload).draft).toMatchObject({ info: { configName: target.id, displayName: 'Atlas Edited' } })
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
  const read = vi.fn().mockResolvedValueOnce({ value: profileDefaults(game.id, game.name) })
    .mockResolvedValueOnce({ value: { info: { displayName: 'Atlas Edited' }, launch: { args: '--concurrent' } } })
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
  expect(read).toHaveBeenCalledTimes(2)
  expect(field(root, 'game.info.displayName').value).toBe('Atlas Edited')
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized'))
  expect(root.querySelector('.el-message')).toBeNull()
  expect(save).toHaveBeenCalledOnce()
})

test('游戏表单不再分配加载器，宿主报告清理失败时保留其他未提交草稿', async () => {
  const profile = profileDefaults(game.id, game.name)
  profile.launch.migotoEnabled = true
  const read = vi.fn().mockResolvedValue({ value: profile })
  const save = vi.fn(saveProfileDraft)
    .mockImplementationOnce(saveProfileDraft)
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
  expect(root.querySelector('input[aria-describedby][type="checkbox"]')).toBeNull()
  // 未保存的草稿不提供直接离开编辑器的入口，以免更改丢失。
  expect(root.querySelector('.loader-settings')).toBeNull()
  button(root, 'game.settings.save').click()
  // 原部署未动时不应复读覆盖草稿；随后另一次提交才模拟部分清理。
  expect((await notice('未改动部署文件')).textContent).toContain('[诊断 a-2-3]')
  expect(read).toHaveBeenCalledOnce()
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

test.each(['dx12', 'zzmidx12', 'wwmi-dx12'] as const)('启动表单仅显示已分配的加载器并链接到游戏设置（%s）', async mode => {
  const profile = profileDefaults(game.id, game.name)
  Object.assign(profile.launch, { migotoMode: mode, migotoEnabled: true })
  const read = vi.fn().mockResolvedValue({ value: profile })
  const save = vi.fn(saveProfileDraft)
  const loaderCheck = vi.fn()
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game, status: installStatus({ installed }), initialSection: 'launch', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: {
      read, save, loaderCheck, paths: vi.fn().mockResolvedValue({ value: { executable: '', cwd: '' } }),
      preview: vi.fn().mockResolvedValue({ value: { command: '' } }),
    } } },
  })
  await vi.waitFor(() => expect(root.querySelector('.loader-settings')?.getAttribute('href')).toBe('/settings?section=mod-management&game=' + game.id))
  expect(root.querySelector('.mode-picker, input[aria-describedby][type="checkbox"]')).toBeNull()
  expect(loaderCheck).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()
})
