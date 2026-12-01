import { ref, shallowRef } from 'vue'
import { cacheExpiryKey, cacheValue, type CacheAutomaticStatus, type CacheBridge, type CacheCleanupStatus } from '@/features/storage/cache'
import { useUiText } from '@/composables/useUiText'
import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'

type Observation = { leave: AbortController, timer?: ReturnType<typeof setTimeout>, pending?: Promise<void> }

// 读取后台回执时记住人工操作的世代，迟到的响应不能替换这之后的操作结果。
export type AutomaticSnapshotRequest = { bridge: CacheBridge, id: string, revision: number, signal: AbortSignal }
type Observer = { revision: () => number, follow: (request: AutomaticSnapshotRequest) => Promise<void>,
  notifyCleanup: (report: CacheCleanupStatus) => void }

export function useCacheAutomaticStatus({ revision, follow, notifyCleanup }: Observer) {
  const t = useUiText()
  // 策略状态与清理进度独立读取；其中一个通道恢复不能清空另一个通道的错误。
  const automatic = shallowRef<CacheAutomaticStatus>()
  const automaticFailure = ref('')
  const automaticCleanup = shallowRef<CacheCleanupStatus>()
  const automaticCleanupFailure = ref('')
  // 定时器跟随单次可见会话，页面重新打开时继续查询宿主当前的真实状态。
  let observation: Observation | undefined
  let notified: string | null | undefined

  async function progress(bridge: CacheBridge, id: string | null, signal: AbortSignal) {
    if (automaticCleanup.value?.operationId !== id) {
      automaticCleanup.value = undefined
      automaticCleanupFailure.value = ''
    }
    // 后台和人工批次分别持有回执，同一后台终态也不必在每次状态轮询中重新请求。
    if (!id || (automaticCleanup.value && automaticCleanup.value.phase !== 'cleaning')) return
    try {
      const report = cacheValue(await bridge.cleanStatus(id))
      if (report.operationId !== id) throw new Error('CACHE_AUTOMATIC_PROGRESS_OPERATION_MISMATCH')
      if (signal.aborted) return
      automaticCleanup.value = report
      automaticCleanupFailure.value = ''
      pollRecovered('cache_auto_progress')
    } catch (cause) {
      if (!signal.aborted) automaticCleanupFailure.value = handledFailure('cache_auto_progress', cause,
        { notice: t(cacheExpiryKey(cause) ?? 'cache.automatic.progressFailed'), polling: true })
    }
  }

  function snapshot(bridge: CacheBridge, request: { report: CacheAutomaticStatus, revision: number, signal: AbortSignal }) {
    const { report, revision, signal } = request
    // 空闲与执行中的回执只供状态展示，完成阶段才附带可直接读取的盘点。
    if (report.enabled && report.phase === 'complete' && report.scanId) {
      return follow({ bridge, id: report.scanId, revision, signal })
    }
  }

  function terminal(report: CacheAutomaticStatus) {
    if (!report.enabled || (report.phase !== 'failed' && (!report.cleanId || report.phase !== 'complete'))) return
    const id = report.operationId ?? report.cleanId
    if (notified === id) return
    const cleanup = automaticCleanup.value
    // 关联清理存在时，要等进度返回终态才去重；临时读错不能消耗唯一的通知机会。
    if (report.cleanId && (!cleanup || cleanup.phase === 'cleaning')) return
    notified = id
    if (cleanup && (report.phase === 'complete' || cleanup.phase === 'failed' || cleanup.failed)) {
      notifyCleanup(cleanup)
    } else {
      const notice = t('cache.automatic.failed') + (id ? ` [诊断 ${id}]` : '')
      const text = report.issue ? `${notice}\n${report.issue}` : notice
      showNotification('error', t('cache.title'), text)
    }
  }

  async function check(visit: Observation) {
    const bridge = window.ssmt4Desktop?.cache
    const signal = visit.leave.signal
    if (!bridge || signal.aborted) return
    const submitted = revision()
    try {
      const report = cacheValue(await bridge.autoStatus())
      if (signal.aborted) return
      automatic.value = report
      automaticFailure.value = ''
      pollRecovered('cache_auto_status')
      await Promise.all([progress(bridge, report.cleanId, signal), snapshot(bridge, { report, revision: submitted, signal })])
      if (!signal.aborted) terminal(report)
    } catch (cause) {
      // 已启用期间的暂时故障保留上次状态以便续读，诊断沿用轮询去重策略。
      if (!signal.aborted) automaticFailure.value = handledFailure('cache_auto_status', cause,
        { notice: t('cache.automatic.statusFailed'), polling: true })
    }
    // 只在已知宿主启用时排队。关闭页面时进行中的 IPC 可结束，但不能再发布或续读。
    if (!signal.aborted && automatic.value?.enabled) visit.timer = setTimeout(retryAutomaticStatus, 1000)
  }

  function retryAutomaticStatus() {
    const visit = observation
    if (!visit) return
    // 用户重试和定时轮询共享在途查询，避免两份回执倒序更新界面。
    if (visit.pending) return visit.pending
    clearTimeout(visit.timer)
    visit.pending = check(visit).finally(() => { visit.pending = undefined })
    return visit.pending
  }

  function setCachePageVisible(visible: boolean) {
    if (visible === Boolean(observation)) return
    if (observation) {
      // 放弃所有旧回执而不触碰宿主正在运行的清理。
      observation.leave.abort()
      clearTimeout(observation.timer)
      observation = undefined
      return
    }
    // 首次只读查询用于辨认本轮策略，禁用时不会设置定时器。
    observation = { leave: new AbortController() }
    void retryAutomaticStatus()
  }

  return { automatic, automaticFailure, automaticCleanup, automaticCleanupFailure, retryAutomaticStatus, setCachePageVisible }
}
