import { computed, ref, shallowReactive } from 'vue'
import { downloadKindLabel, type DownloadJob, type DownloadHistoryPage } from '@/desktop/bridge'
import { showNotification, showProgressNotification } from '@/features/feedback/notifications'
import { activeDownloadJob, jobPhaseKey, jobProgress } from '@/features/downloads/jobs'
import { downloadJobReason } from '@/features/downloads/notices'

// ID 是正 i64 的规范字符串，按长度再按字典序即可比较，无需丢精度地转为 Number。
function compareIds(left: string, right: string) {
  return left.length - right.length || left.localeCompare(right)
}

type Origin = 'active' | 'control' | 'submitted' | 'head' | 'older'
export function useDownloadLedger(t: (key: string, params?: Record<string, string | number>) => string) {
  const running = shallowReactive(new Map<string, DownloadJob>())
  const finished = shallowReactive(new Map<string, DownloadJob>())
  const active = computed(() => [...running.values()].sort((a, b) => compareIds(a.jobId, b.jobId)))
  const history = computed(() => [...finished.values()].sort((a, b) => compareIds(b.jobId, a.jobId)))
  const historyCursor = ref<string | null>(null)
  const completed = shallowReactive<Record<string, number>>({ game: 0, migoto: 0, remoteMod: 0, launcherInstaller: 0 })
  const migotoPublications = shallowReactive<Record<string, number>>({})
  const completedRemoteMods = shallowReactive<Record<string, number>>({})
  // 卡片关闭或到期后保留展示记录，后续轮询不重开。
  const cards = new Map<string, (() => void) | null>()
  // 展示行会被清空，已处理的任务号仍能阻止旧活动快照复活、重复通知或重复计数。
  const settled = new Set<string>()
  let historyRevision: string | undefined
  let lastHead: string | undefined

  function showProgress(job: DownloadJob, submitted: boolean) {
    const id = job.jobId
    if (cards.has(id)) return
    // 恢复大量队列时不堆叠等待卡片；真正开始工作或用户亲自入队时才打开。
    if (!submitted && (job.phase === 'queued' || job.phase === 'paused')) return
    // 同一批快照可能马上合并终态。等归并结束再开卡片，避免关闭尚未入场的通知。
    queueMicrotask(() => {
      const current = running.get(id)
      if (current && !cards.has(id)) openProgress(current)
    })
  }

  function jobTitle(job: DownloadJob) {
    return t('download.job.title', { kind: downloadKindLabel(job.kind, t), name: job.name })
  }

  function openProgress(job: DownloadJob) {
    const id = job.jobId
    // 通知退场时活动项已移入历史，保留退出前最后一帧，不闪回初始字节数。
    let last = job
    const { close: dismiss } = showProgressNotification(jobTitle(job), () => {
      last = running.get(id) ?? last
      return jobProgress(last, t)
    }, () => {
      if (cards.get(id) === dismiss) cards.set(id, null)
    })
    cards.set(id, dismiss)
  }

  function finishNotice(job: DownloadJob) {
    const dismiss = cards.get(job.jobId)
    const tracked = cards.delete(job.jobId)
    if (tracked) dismiss?.()
    // 进度卡片离场不影响结果通知；只有已发布的安装才发成功通知。
    const type = job.phase === 'failed' ? 'error' : job.phase === 'complete' ? 'success' : 'info'
    const label = t(jobPhaseKey(job))
    // 3DMigoto 的失败已在宿主记录，提示保留任务号供检索，不重复记日志。
    const task = job.phase === 'failed' ? t('download.job.reference', { id: job.jobId }) : ''
    const text = [label, downloadJobReason(job, t), task].filter(Boolean).join(' · ')
    showNotification(type, jobTitle(job), job.kind === 'migoto' && job.phase === 'failed' ? { text, logKey: false } : text)
  }

  function recordCompletion(job: DownloadJob) {
    completed[job.kind] = (completed[job.kind] ?? 0) + 1
    // 缺少工作区的旧回执仍展示历史和通知，不猜测刷新目标。
    if (job.kind !== 'remoteMod' || !('remoteMod' in job) || !job.remoteMod) return
    const { game, task, workspace } = job.remoteMod
    const target = `${game}:${task}:${workspace}`
    completedRemoteMods[target] = (completedRemoteMods[target] ?? 0) + 1
  }

  function trackMigotoPublication(job: DownloadJob, origin: Origin, known: boolean) {
    if (job.kind !== 'migoto' || !('releaseId' in job) || job.phase !== 'complete' || origin === 'older') return
    // 重复入队也可能确认本地收据，通知依赖复检但不重复结算。
    if (known && origin !== 'submitted') return
    migotoPublications[job.releaseId] = (migotoPublications[job.releaseId] ?? 0) + 1
  }

  function mergeFinished(job: DownloadJob, origin: Origin) {
    // 命令可能在其它窗口清空前结算、清空后才回包。它可立即通知，但不能单独恢复展示行：
    // 只认历史页，或与首屏对账后为消失的任务重取的 get；显式隐藏的回执总是撤下该行。
    if (job.historyCleared) return finished.delete(job.jobId)
    if (origin !== 'control' && origin !== 'submitted' && !finished.has(job.jobId)) finished.set(job.jobId, job)
    return false
  }

  function settle(job: DownloadJob, origin: Origin) {
    const known = settled.has(job.jobId)
    trackMigotoPublication(job, origin, known)
    if (mergeFinished(job, origin) || known) return
    settled.add(job.jobId)
    const tracked = running.delete(job.jobId)
    if (job.phase === 'complete' && (tracked || origin !== 'older')) recordCompletion(job)
    // 第一次读历史和加载更早记录不产生通知，只有观察过的活动任务公告结果。
    if (tracked || origin === 'submitted') finishNotice(job)
  }

  function mergeJob(job: DownloadJob, origin: Origin) {
    if (!activeDownloadJob(job)) return settle(job, origin)
    if (settled.has(job.jobId) || origin === 'head' || origin === 'older') return
    const previous = running.get(job.jobId)
    running.set(job.jobId, job)
    showProgress(job, origin === 'submitted')
    // 首次看到任务只记录基线，不重放恢复时已在等待的操作。
    if (!previous) return
    if (job.actions?.includes('reviewInstaller') && !previous.actions?.includes('reviewInstaller')) {
      showNotification('info', jobTitle(job), t('download.installer.reviewNotice'))
    } else if (job.phase === 'paused' && job.error && (previous.phase !== 'paused' || !previous.error)) {
      // 宿主只在网络自动暂停时为 paused 附带错误原因，手动暂停的原因为空。
      const logKey = 'download.job.networkPausedNotice'
      showNotification('warning', jobTitle(job), { text: t(logKey, { reason: job.error }), logKey })
    }
  }

  function resetHistory() {
    finished.clear()
    historyCursor.value = null
    lastHead = undefined
  }

  function acceptPage(generation: string, older: boolean) {
    if (generation === historyRevision) return true
    if (historyRevision !== undefined && compareIds(generation, historyRevision) < 0) return false
    historyRevision = generation
    resetHistory()
    // 请求旧尾页期间其它窗口清空过。新世代必须从首屏开始，不能消费旧游标。
    return !older
  }

  function mergeHistory(page: DownloadHistoryPage, older: boolean) {
    if (!acceptPage(page.historyRevision, older)) return false
    for (const job of page.items) mergeJob(job, older ? 'older' : 'head')
    // 新首屏与旧首屏无交集时，两者间可能还有漏页，需要从新的尾游标继续。
    const tail = page.nextCursor
    if (older || !tail || !lastHead || compareIds(tail, lastHead) > 0) historyCursor.value = tail
    if (!older) lastHead = page.items[0]?.jobId
    return true
  }

  function clear() {
    for (const dismiss of cards.values()) dismiss?.()
    cards.clear()
    running.clear()
    settled.clear()
    historyRevision = undefined
    resetHistory()
  }

  return { active, history, completed, migotoPublications, completedRemoteMods, historyCursor, mergeJob, mergeHistory, resetHistory, clear }
}
