import { errorText, replyValue, type GameRulesPreview } from '@/desktop/bridge'
import { handledFailure } from '@/diagnostics/operations'
import { gameMaintenanceSample } from '@/features/games/maintenance'

// 这些固定默认值由宿主在 steam_deck 生效时注入，不属于配置草稿。
export const steamDeckEnvironment = { STEAMDECK: '1', SteamOS: '1' } as const

export function useGameRulesPreview(gameId: () => string | undefined, jobId: () => string | undefined) {
  const preview = shallowRef<GameRulesPreview | null>(null), reading = ref(false), error = ref('')
  const fallback = 'game.rules.previewFailed', t = useUiText()
  let revision = 0

  // 受理新操作时撤下旧修订，同时作废可能尚在途的预览请求。
  function clear() {
    revision++
    preview.value = null; reading.value = false; error.value = ''
  }

  async function refresh() {
    clear()
    const game = gameId(), job = jobId()
    const bridge = typeof window === 'undefined' ? undefined : window.ssmt4Desktop?.downloads
    if (!game || !job || !bridge?.previewRules) return
    const token = revision
    // 搬迁、切换游戏或关闭设置后，不显示已离开页面的回执。
    const current = () => token === revision && game === gameId() && job === jobId()
    reading.value = true
    try {
      const snapshot = await replyValue(bridge.previewRules(game, job), fallback)
      if (current()) preview.value = snapshot
    } catch (cause) {
      if (current()) error.value = handledFailure('game_maintenance', cause, { notice: errorText(cause, fallback), gameId: game, taskId: job })
    } finally {
      if (current()) reading.value = false
    }
  }

  // 打开设置或切换安装代次时重读；后台终态则沿用已有维护采样。
  watch([gameId, jobId], () => void refresh(), { immediate: true })
  watch(gameMaintenanceSample, sample => {
    const report = sample?.result.status?.maintenance
    if (!report || sample?.gameId !== gameId() || report.jobId !== jobId()) return
    // 只跟随同一安装的规则终态；已受理不等于已经写入。
    if (report.phase !== 'running' && (report.action === 'apply' || report.action === 'restore')) void refresh()
  })
  onScopeDispose(() => { revision++ })
  // 读取失败可重试，但不能用旧快照继续提交另一轮规则。
  useFeedbackNotice(() => error.value ? {
    type: 'error', title: t('game.rules.preview'), text: t(error.value),
    action: { label: t('game.common.retry'), run: refresh, disabled: () => reading.value },
  } : undefined)

  return { preview, reading, refresh, clear }
}
