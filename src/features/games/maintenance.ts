import { shallowReactive, shallowRef } from 'vue'
import { diagnosticSuffix, handledFailure, pollRecovered } from '@/diagnostics/operations'
import { errorText, replyValue, type GameDirectoryUpdate, type GameInstallStatus, type GameMaintenance, type ProtonReply } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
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
    const notice = gameErrorKey(cause) ?? errorText(cause, fallback)
    return { status: null, error: handledFailure('game_status', cause, { notice, gameId: game, polling: true }) }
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

// 本地化稳定错误码时替换宿主文案，但仍保留可检索原故障的诊断号。
export function gameResultError(report: { error?: string | null, errorCode?: string | null }, t: Translate) {
  const key = gameErrorKey(report), error = report.error ?? ''
  return key ? t(key) + (diagnosticSuffix.exec(error)?.[0] ?? '') : error
}

// 后台通知附上详情入口，从详情页主动打开的通知无需再指向当前页。
export function showGameMaintenanceResult(report: GameMaintenance, game: string, { t, followUp = false }: { t: Translate, followUp?: boolean }) {
  const { jobId, action, phase } = report
  const label = labels[action], target = `${game} · #${jobId}`
  if (phase === 'complete') {
    showNotification('success', t(label.complete), target + verifiedCount(report, t))
    return
  }
  if (phase !== 'failed' && phase !== 'interrupted') return
  const interrupted = phase === 'interrupted'
  const title = t(interrupted ? 'game.maintenance.interrupted' : label.failed)
  const detail = gameResultError(report, t) || t('game.maintenance.noDetail')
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

function followStatus(gameId: string, pending: (status: GameInstallStatus) => boolean) {
  let inFlight: Promise<void> | undefined, timer: number | undefined
  async function sample() {
    let retry = false
    try {
      const result = await readGameInstallStatus(gameId)
      gameMaintenanceSample.value = { gameId, result }
      // 读取失败不代表操作失败；继续等宿主报告。
      if (!result.status) { retry = true; return }
      retry = pending(result.status)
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

// 运行中的读取可由任一页面接管；只有命令被受理才注册终态通知。
async function startFollowedCommand<T>(
  gameId: string, command: () => Promise<ProtonReply<T>>, { unavailable, valid }: { unavailable: string, valid: (value: T) => boolean },
) {
  // 空占位也算互斥，防止两个界面在同一受理回执前并发提交。
  if (gameMaintenanceState.has(gameId)) return
  gameMaintenanceState.set(gameId, null)
  try {
    const receipt = await replyValue(command(), unavailable)
    if (!valid(receipt)) throw new Error(unavailable)
  } catch (cause) {
    // 未受理的操作没有可轮询的回执；清除占位让用户立即重试。
    gameMaintenanceState.delete(gameId)
    throw cause
  }
  // 受理回执确保下面的读请求在这次操作之后发出，不会采用在途的旧终态。
  return true
}

export async function startGameMaintenance(
  operation: Operation, command: () => Promise<ProtonReply<GameMaintenance>>, { unavailable, t }: { unavailable: string, t: Translate },
) {
  const { gameId, jobId, action } = operation
  if (!await startFollowedCommand(gameId, command, { unavailable,
    valid: receipt => receipt.jobId === jobId && receipt.action === action && receipt.phase === 'running' })) return
  followStatus(gameId, status => {
    const item = matchingReport(status, operation)
    if (!item) return false
    if (item.phase === 'running') return true
    showGameMaintenanceResult(item, operation.gameName || gameId, { t, followUp: true })
    return false
  })
}

type UpdateOperation = { gameId: string, jobId: string, gameName?: string } &
  ({ action: 'check', quality: string, previousToken?: string } | { action: 'apply', token: string })

export function showGameDirectoryUpdateResult(report: GameDirectoryUpdate, game: string, t: Translate) {
  const { phase, version } = report
  if (phase === 'checking' || phase === 'applying') return
  const title = t(`game.update.${phase}`)
  const target = version ? `${game} · ${version}` : game
  const error = gameResultError(report, t)
  const text = error ? `${target} · ${error}` : target
  showNotification(phase === 'interrupted' ? 'warning' : phase === 'failed' ? 'error' : 'success', title, text)
}

function matchesUpdate(status: GameInstallStatus, operation: UpdateOperation) {
  const report = status.externalUpdate
  if (!report || status.imported?.jobId !== operation.jobId) return
  // 检查会生成新令牌；恢复只认用户此次确认的旧令牌，不能采用另一次检查的回执。
  if (operation.action === 'check') {
    if (report.token !== operation.previousToken && report.quality === operation.quality) return report
  } else if (report.token === operation.token) return report
}

function checkedTarget(report: GameDirectoryUpdate) {
  // 匹配的空差异由只读检查直接验证；有写入的终态不能算作本轮检查的结果。
  return report.phase === 'complete' && report.added === 0 && report.replaced === 0
}

export async function startGameDirectoryUpdate(
  operation: UpdateOperation, command: () => Promise<ProtonReply<{ ok: true }>>, { unavailable, t }: { unavailable: string, t: Translate },
) {
  const { gameId, action } = operation
  if (!await startFollowedCommand(gameId, command, { unavailable, valid: receipt => receipt.ok === true })) return
  followStatus(gameId, status => {
    const report = matchesUpdate(status, operation)
    if (!report) return false
    // 受理不是成功；仅本动作的宿主终态可以触发通知，不重放别的窗口提交的动作。
    if (action === 'check' ? report.phase === 'checking' : report.phase === 'applying') return true
    const settled = action === 'check'
      ? report.phase === 'ready' || report.phase === 'failed' || checkedTarget(report)
      : report.phase === 'complete' || report.phase === 'interrupted'
    if (settled) {
      showGameDirectoryUpdateResult(report, operation.gameName || gameId, t)
    }
    return false
  })
}
