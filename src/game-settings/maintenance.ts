import { shallowReactive, shallowRef } from 'vue'
import { diagnosticSuffix, handledFailure, pollRecovered } from '@/diagnostics'
import { errorText, replyValue, type GameInstallStatus, type GameMaintenance, type ProtonReply } from '@/desktop'
import { showNotification } from '@/feedback'
import { gameErrorKey } from './error.ts'

type Action = GameMaintenance['action']
type Translate = (key: string, params?: Record<string, string | number>) => string
type Operation = { gameId: string, jobId: string, action: Action, gameName?: string }
export type GameInstallStatusRead = { status: GameInstallStatus | null, error: string }
const fallback = 'game.install.readFailed'

export async function readGameInstallStatus(game?: string): Promise<GameInstallStatusRead> {
  if (!game) return { status: null, error: 'game.install.sourceMissing' }
  const bridge = typeof window === 'undefined' ? undefined : window.ssmt4Desktop?.downloads
  if (!bridge) return { status: null, error: 'game.install.desktopOnly' }
  try {
    const status = await replyValue(bridge.gameStatus(game), fallback)
    // 即使 IPC 成功，返回的登记也必须属于本次查询的游戏。
    if (status.gameId !== game) throw new Error(fallback)
    pollRecovered('game_status', { gameId: game })
    return { status, error: '' }
  } catch (cause) {
    // 通信失败不能继续使用旧登记执行破坏性操作；保留显式重试入口。
    return { status: null, error: handledFailure('game_status', cause, { notice: errorText(cause, fallback), gameId: game, polling: true }) }
  }
}

// 空值表示正在等受理；受理后，前台刷新和后台定时器共享同一次查询。
export const gameMaintenanceState = shallowReactive(new Map<string, (() => Promise<void>) | null>())
export const gameMaintenanceSample = shallowRef<{ gameId: string, result: GameInstallStatusRead }>()

const labels = {
  verify: { action: 'game.maintenance.verify', complete: 'game.maintenance.verifyComplete', failed: 'game.maintenance.verifyFailed' },
  uninstall: { action: 'game.maintenance.uninstall', complete: 'game.maintenance.uninstallComplete', failed: 'game.maintenance.uninstallFailed' },
  apply: { action: 'game.maintenance.apply', complete: 'game.maintenance.applyComplete', failed: 'game.maintenance.rulesFailed' },
  restore: { action: 'game.maintenance.restore', complete: 'game.maintenance.restoreComplete', failed: 'game.maintenance.rulesFailed' },
}

// 宿主不一定知道校验数；未知不能显示为零，该计数也不用于其他维护动作。
function verifiedCount({ action, verifiedFiles }: GameMaintenance, t: Translate) {
  if (action !== 'verify' || verifiedFiles === null) return ''
  return ' · ' + t('game.maintenance.filesVerified', { n: verifiedFiles.toLocaleString() })
}

// 后台通知附上详情入口，从详情页主动打开的通知无需再指向当前页。
export function showGameMaintenanceResult(report: GameMaintenance, game: string, { t, followUp = false }: { t: Translate, followUp?: boolean }) {
  const { jobId, action, phase, error } = report
  const label = labels[action], target = `${game} · #${jobId}`
  if (phase === 'complete') {
    showNotification('success', t(label.complete), target + verifiedCount(report, t))
    return
  }
  if (phase !== 'failed' && phase !== 'interrupted') return
  const interrupted = phase === 'interrupted'
  const title = t(interrupted ? 'game.maintenance.interrupted' : label.failed)
  const key = gameErrorKey(report)
  // 本地化稳定错误码时替换宿主文案，但仍保留可检索原故障的诊断号。
  const detail = key ? t(key) + (diagnosticSuffix.exec(error ?? '')?.[0] ?? '') : error || t('game.maintenance.noDetail')
  const parts = [target, t(label.action), detail]
  if (followUp) parts.push(t('game.maintenance.followUp'))
  showNotification(interrupted ? 'warning' : 'error', title, parts.join(' · '))
}

// 宿主只保留最新维护回执，不能把另一个操作或安装代次的终态当成本次结果。
function matchingReport({ maintenance, installed, job }: GameInstallStatus, { jobId, action }: Operation) {
  // 卸载成功可清除安装登记；此时仍允许同一任务的卸载回执作为终态。
  const current = installed?.jobId ?? job?.jobId
  if (current && current !== jobId) return
  if (maintenance?.jobId === jobId && maintenance.action === action) return maintenance
}

function followMaintenance(operation: Operation, t: Translate) {
  const { gameId } = operation
  let inFlight: Promise<void> | undefined, timer: number | undefined
  async function sample() {
    let retry = false
    try {
      const result = await readGameInstallStatus(gameId)
      gameMaintenanceSample.value = { gameId, result }
      // 读取失败不代表操作失败；继续等宿主报告。
      if (!result.status) { retry = true; return }
      const item = matchingReport(result.status, operation)
      if (!item) return
      if (item.phase === 'running') { retry = true; return }
      showGameMaintenanceResult(item, operation.gameName || gameId, { t, followUp: true })
    } finally {
      // 先释放在途标记，定时刷新才能发起下一次查询。
      inFlight = undefined
      if (retry) timer = window.setTimeout(refresh, 1000)
      else gameMaintenanceState.delete(gameId)
    }
  }
  function refresh() {
    // 前台刷新接管到期前的轮询时不能留下第二个定时器。
    clearTimeout(timer)
    return inFlight ??= sample()
  }
  gameMaintenanceState.set(gameId, refresh)
  void refresh()
}

export async function startGameMaintenance(
  operation: Operation, command: () => Promise<ProtonReply<GameMaintenance>>, { unavailable, t }: { unavailable: string, t: Translate },
) {
  const { gameId, jobId, action } = operation
  if (gameMaintenanceState.has(gameId)) return
  gameMaintenanceState.set(gameId, null)
  try {
    const receipt = await replyValue(command(), unavailable)
    if (receipt.jobId !== jobId || receipt.action !== action || receipt.phase !== 'running') throw new Error(unavailable)
  } catch (cause) {
    // 未受理的操作没有可轮询的回执；清除占位让用户立即重试。
    gameMaintenanceState.delete(gameId)
    throw cause
  }
  // 受理回执确保下面的读请求在这次操作之后发出，不会采用在途的旧终态。
  followMaintenance(operation, t)
}
