import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import GameRulesSettings from '../../../src/components/games/install/GameRulesSettings.vue'
import GameSettingsDialog from '../../../src/components/games/profile/GameSettingsDialog.vue'
import type { GameMaintenance, GameRulesPreview, ProtonReply } from '../../../src/desktop/bridge'
import { profileDefaults } from '../../../src/features/games/profile'
import { mountSurface } from '../support/mount'
import { button, enter, field, installed, installStatus, notice, resource, saveProfileDraft, t } from './fixtures'

// 同时保留文件改名和结构化值变更，避免预览退化为笼统的规则数。
const ready: GameRulesPreview = {
  phase: 'ready', revision: 'signed-r7', blocked: false, bytes: '320', launcher: 'atlas.exe', paths: [],
  launchEnvironment: [{ key: 'DEVICE_MODE', value: 'portable' }, { key: 'DEVICE_THEME', value: 'compact' }],
  rules: [{ action: 'disable', path: 'old.dll' },
    { action: 'set_field', path: 'config.json', key_path: ['video', 'quality'], from: 'high', to: 'medium' },
    { action: 'set_field', path: 'KRSDKConfig.json', key_path: ['KR_ChannelId'], to: '205' },
    { action: 'steam_deck' }],
}

function mountRules(downloads: Record<string, unknown>) {
  const locked = ref(false)
  return mountSurface({ render: () => h(GameRulesSettings, {
    gameId: 'atlas', gameName: 'Atlas', jobId: installed.jobId, locked: locked.value,
  }) }, { globals: { ssmt4Desktop: { downloads } } }).then(surface => ({ ...surface, locked }))
}

test('预览、应用和还原跟随同一安装的真实终态', async () => {
  // 先受理，再让安装状态报告终态；其间不能显示为已应用。
  let result: GameMaintenance | null = null
  const gate = Promise.withResolvers<void>()
  const gameStatus = async () => { await gate.promise; return { value: installStatus({ installed, maintenance: result }) } }
  const applied: GameRulesPreview = {
    ...ready, phase: 'applied', bytes: '0', steamDeck: true,
    rules: [{ action: 'disable', path: 'old.dll' }, { action: 'set_field', path: 'config.json' }],
    paths: ['old.dll.disable', 'config.json'],
  }
  const previewRules = vi.fn<() => Promise<ProtonReply<GameRulesPreview>>>()
    .mockResolvedValueOnce({ value: ready })
    .mockResolvedValueOnce({ value: applied })
    .mockResolvedValue({ value: ready })
  const applyRules = vi.fn(async () => {
    result = { jobId: installed.jobId, action: 'apply', phase: 'complete', error: null, verifiedFiles: null }
    return { value: { ...result, phase: 'running' as const } }
  })
  const restoreRules = vi.fn(async () => {
    result = { jobId: installed.jobId, action: 'restore', phase: 'complete', error: null, verifiedFiles: null }
    return { value: { ...result, phase: 'running' as const } }
  })
  const { root } = await mountRules({ previewRules, applyRules, restoreRules, gameStatus })
  // 预览仍显示将落地的文件名和字段值，而不是只有数量。
  await vi.waitFor(() => expect(root.textContent).toContain('old.dll.disable'))
  expect(root.textContent).toContain('video.quality "high" → "medium"')
  expect(root.textContent).toContain('KR_ChannelId → "205"')
  expect(root.textContent).toContain('DEVICE_MODE=portable · DEVICE_THEME=compact')
  expect(root.textContent).toContain('atlas.exe')
  expect(root.textContent).toContain('320')

  // 已受理的回执不能把仍在等待确认的预览标成已应用。
  button(root, 'game.maintenance.apply').click()
  expect(applyRules).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId, 'signed-r7')
  expect(root.textContent).not.toContain(t('game.rules.applied'))
  gate.resolve()
  await notice(t('game.maintenance.applyComplete'))
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.applied')))
  // 已应用列表必须区分动作；不能重复提交同一修订。
  const fileActions = root.querySelector('.rules-list')?.textContent
  expect(fileActions).toContain('old.dll.disable')
  expect(fileActions).toContain(t('game.rules.setField'))
  expect(fileActions).toContain('config.json')
  expect(root.querySelector('.editor-actions')?.textContent).not.toContain(t('game.maintenance.apply'))

  // 还原终态出现后，看到的是可重新预览的声明，而不是上次生效结果。
  button(root, 'game.maintenance.restore').click()
  await notice(t('game.maintenance.restoreComplete'))
  expect(restoreRules).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.notApplied')))
  expect(root.textContent).not.toContain(t('game.rules.applied'))
})

test('重开设置显示旧回执的已应用路径，不推断没有记录的动作', async () => {
  const previewRules = vi.fn().mockResolvedValue({
    value: { ...ready, phase: 'applied', rules: [], paths: ['mods/config.ini'], launcher: null, launchEnvironment: undefined, launchEnvironmentError: '缺少环境声明' },
  })
  const { root } = await mountRules({ previewRules })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.applied')))
  expect(root.textContent).toContain('mods/config.ini')
  // 声明问题与历史收据分开显示，旧预览的变量不能进入这次回执。
  expect(root.textContent).toContain('缺少环境声明')
  expect(root.textContent).not.toContain('DEVICE_MODE')
  expect(root.querySelector('.rules-list')).toBeNull()
  expect(button(root, 'game.maintenance.restore').disabled).toBe(false)
})

test('规则读取可重试，空预览不给出应用入口，受理失败清除旧预览', async () => {
  const previewRules = vi.fn<() => Promise<ProtonReply<GameRulesPreview>>>()
    .mockResolvedValueOnce({ error: '测试：规则目录不可读' })
    // 可重试的拒绝与没有匹配规则是不同状态。
    .mockResolvedValueOnce({ value: { ...ready, rules: [], launcher: null, paths: [] } })
    .mockResolvedValueOnce({ value: ready })
  const applyRules = vi.fn().mockResolvedValue({ error: '测试：预览的修订已过期' })
  const { root, locked } = await mountRules({ previewRules, applyRules })
  const preview = button(root, 'game.rules.preview')
  // 自动读回执是只读；安装维护仍禁止手动预览及提交。
  locked.value = true
  await nextTick()
  expect(preview.disabled).toBe(true)
  locked.value = false
  await nextTick()
  // 读取失败可从通知重试；没有匹配规则是正常结果而非另一条错误。
  const unreadable = await notice('测试：规则目录不可读')
  button(unreadable, 'game.common.retry').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.noMatch')))
  expect(root.querySelector('.editor-actions')).toBeNull()
  preview.click()
  await vi.waitFor(() => expect(root.querySelector('.rules-list')).not.toBeNull())
  // 受理阶段已经拒绝旧修订，不能继续让用户重复提交旧预览。
  button(root, 'game.maintenance.apply').click()
  await notice('测试：预览的修订已过期')
  expect(root.querySelector('.rules-list')).toBeNull()
})

test('规则的启动前置和环境变量只读显示，同名自定义值不被改写', async () => {
  const target = resource()
  const profile = profileDefaults(target.id, target.name)
  profile.launch.env = [{ key: 'DEVICE_THEME', value: '0' }]
  const read = vi.fn(async () => ({ value: profile }))
  const save = vi.fn(saveProfileDraft)
  // 规则来自安装回执，与从数据库读取的配置草稿不是同一份数据。
  const previewRules = async () => ({ value: { ...ready, phase: 'applied', launcher: 'tools/wrapper.exe', steamDeck: true, rules: [] } })
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: target, status: installStatus({ installed }), initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { downloads: { previewRules }, gameProfiles: { read, save,
      paths: async () => ({ value: { executable: '', cwd: '' } }),
      preview: async () => ({ value: { command: '' } }),
    } } },
  })
  const launchTab = [...root.querySelectorAll<HTMLButtonElement>('.editor-rail nav button')]
    .find(tab => tab.textContent?.endsWith(t('game.settings.launchTab')))!
  launchTab.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.injectedEnvironment')))
  expect(root.textContent).toContain('tools/wrapper.exe')
  expect(root.textContent).toContain('DEVICE_MODE=portable')
  expect(root.textContent).toContain('DEVICE_THEME=compact')
  // 用户可识别哪个默认值被覆盖，但这里只能编辑自己的配置行。
  expect(root.textContent).toContain(t('game.rules.overriddenByCustom'))
  expect(field<HTMLInputElement>(root, 'game.launch.variableValue').value).toBe('0')
  expect(root.querySelectorAll('input[placeholder="KEY"]')).toHaveLength(1)

  // 保存其他草稿值后，规则默认值仍不属于可导出的配置。
  await enter(field(root, 'game.launch.args'), '-windowed')
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  const [, payload] = save.mock.lastCall!
  const { draft } = JSON.parse(payload)
  expect(draft.launch.env).toEqual([{ key: 'DEVICE_THEME', value: '0' }])
})
