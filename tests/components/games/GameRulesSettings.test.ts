import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import GameRulesSettings from '../../../src/components/games/install/GameRulesSettings.vue'
import type { GameMaintenance, GameRulesPreview, ProtonReply } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, installed, installStatus, notice, t } from './fixtures'

// 同时保留文件改名和结构化值变更，避免预览退化为笼统的规则数。
const ready: GameRulesPreview = {
  phase: 'ready', revision: 'signed-r7', blocked: false, bytes: '320', launcher: 'atlas.exe', paths: ['mods/config.ini'],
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

test('规则预览显示文件变更，应用和还原发送与登记绑定的命令', async () => {
  // 两次维护操作都先受理，再由读取返回独立的终态。
  let result: GameMaintenance | null = null
  const gameStatus = async () => ({ value: installStatus({ installed, maintenance: result }) })
  const previewRules = vi.fn<() => Promise<ProtonReply<GameRulesPreview>>>()
    .mockResolvedValueOnce({ value: ready })
    .mockResolvedValueOnce({ value: { ...ready, phase: 'applied', blocked: true } })
  const applyRules = vi.fn(async () => {
    result = { jobId: installed.jobId, action: 'apply', phase: 'complete', error: null, verifiedFiles: null }
    return { value: { ...result, phase: 'running' as const } }
  })
  const restoreRules = vi.fn(async () => {
    result = { jobId: installed.jobId, action: 'restore', phase: 'complete', error: null, verifiedFiles: null }
    return { value: { ...result, phase: 'running' as const } }
  })
  const { root } = await mountRules({ previewRules, applyRules, restoreRules, gameStatus })
  const preview = button(root, 'game.rules.preview')
  preview.click()
  // 应展示将落地的文件名及改动前后值，而不仅是服务器原文。
  await vi.waitFor(() => expect(root.textContent).toContain('old.dll.disable'))
  expect(previewRules).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
  expect(root.textContent).toContain('video.quality "high" → "medium"')
  expect(root.textContent).toContain('KR_ChannelId → "205"')
  expect(root.textContent).toContain('STEAMDECK=1 · SteamOS=1')
  expect(root.textContent).toContain('mods/config.ini')
  expect(root.textContent).toContain('atlas.exe')
  expect(root.textContent).toContain('320')
  // 应用使用刚看到的修订，后续预览不是原修订的隐式重放。
  button(root, 'game.maintenance.apply').click()
  await notice(t('game.maintenance.applyComplete'))
  expect(applyRules).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId, 'signed-r7')
  expect(root.querySelector('.rules-list')).toBeNull()
  // 结算后重新读取，才能获知规则此时处于已应用状态。
  preview.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.rules.applied')))
  // 不完整的执行能力会阻止再次应用，但允许已有规则回滚。
  expect(button(root, 'game.maintenance.apply').disabled).toBe(true)
  button(root, 'game.maintenance.restore').click()
  await notice(t('game.maintenance.restoreComplete'))
  expect(restoreRules).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
})

test('规则读取可重试，空预览不给出应用入口，受理失败清除旧预览', async () => {
  const previewRules = vi.fn<() => Promise<ProtonReply<GameRulesPreview>>>()
    .mockResolvedValueOnce({ error: '测试：规则目录不可读' })
    .mockResolvedValueOnce({ value: { ...ready, rules: [], launcher: null, paths: [] } })
    .mockResolvedValueOnce({ value: ready })
  const applyRules = vi.fn().mockResolvedValue({ error: '测试：预览的修订已过期' })
  const { root, locked } = await mountRules({ previewRules, applyRules })
  const preview = button(root, 'game.rules.preview')
  // 安装正在维护时连预览也被锁，不能用旧的安装读取建立预览。
  locked.value = true
  await nextTick()
  expect(preview.disabled).toBe(true)
  expect(previewRules).not.toHaveBeenCalled()
  locked.value = false
  await nextTick()
  preview.click()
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
