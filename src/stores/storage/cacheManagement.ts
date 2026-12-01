import { defineStore } from 'pinia'
import { computed, reactive, ref, shallowRef } from 'vue'
import { cacheCleanupNotice, cacheExpiryKey, cacheScanNotice, cacheValue, type CacheBridge, type CacheCleanupMode, type CacheCleanupPreview,
  type CacheCleanupStatus, type CacheMemberPage, type CachePage, type CacheSource, type CacheStatus, type CacheSummary, type ScanPhase } from '@/features/storage/cache'
import { useUiText } from '@/composables/useUiText'
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { useCacheAutomaticStatus, type AutomaticSnapshotRequest } from '@/stores/storage/cacheAutomaticStatus'

const waitForPoll = () => new Promise(resolve => setTimeout(resolve, 300))
const previewBatchSize = 96
// Electron 区分省略分类和多传 undefined，默认范围不占用 IPC 参数。
const scopeArgs = (source?: CacheSource): [CacheSource?] => source ? [source] : []

// 范围、勾选及取消信号都属于同一次预览，不能借用之后的页面选择。
type PreviewRequest = { scanId: string, mode: CacheCleanupMode, source?: CacheSource, ids: string[], signal: AbortSignal }

async function buildPreview(bridge: CacheBridge, { scanId, mode, source, ids, signal }: PreviewRequest) {
  let preview = cacheValue(await bridge.preview(scanId, mode, ...scopeArgs(source)))
  // 每批回执替换前一批编号。关闭对话框后，至多等待已经送出的那一批。
  for (let index = 0; index < ids.length && !signal.aborted; index += previewBatchSize) {
    const batch = ids.slice(index, index + previewBatchSize)
    preview = cacheValue(await bridge.previewAdd(preview.previewId, batch))
  }
  return preview
}

async function readSnapshot(bridge: CacheBridge, id: string, source?: CacheSource) {
  // 小计和第一页都成功返回后才替换可见结果，防止显示不同快照的混合信息。
  const scope = scopeArgs(source)
  const [counts, first] = await Promise.all([bridge.summary(id, ...scope), bridge.page(id, 0, ...scope)])
  return { summary: cacheValue(counts), page: cacheValue(first) }
}

function expiredSnapshot(cause: unknown) {
  // 宿主只保留近期快照；旧编号失效是预期结果，附带诊断后缀也不再记录新故障。
  return cacheExpiryKey(cause) === 'cache.scan.expired'
}

async function readAutomaticSnapshot({ bridge, id, signal }: AutomaticSnapshotRequest, source?: CacheSource) {
  const report = cacheValue(await bridge.status(id))
  const ready = report.phase === 'complete' || report.phase === 'partial'
  // 页面隐藏后，已经发出的状态回执可以结束，但不再追加小计和分页请求。
  if (signal.aborted || !ready) return
  return { report, snapshot: await readSnapshot(bridge, id, source) }
}

// 单个窗口中的设置页切换共用快照与选择，宿主负责决定编号是否已过期。
export const useCacheManagementStore = defineStore('cacheManagement', () => {
  const t = useUiText()
  const title = () => t('cache.title')
  const phase = ref<ScanPhase | 'unscanned'>('unscanned')
  const status = shallowRef<CacheStatus>()
  // 每次成功读取都会替换一页；宿主已经冻结的扫描对象不需要深层代理。
  const summary = shallowRef<CacheSummary>()
  const page = shallowRef<CachePage>()
  // 同时只展开一个合并行；成员页的游标与外层扫描列表相互独立。
  const memberPage = shallowRef<CacheMemberPage & { id: string, offset: number }>()
  const offset = ref(0)
  const busy = ref(false)
  const readFailure = shallowRef<{ text: string, retry: () => Promise<void> }>()
  const automaticSnapshotFailure = ref('')
  const selected = reactive(new Set<string>())
  const scanId = ref<string | null>(null)
  const source = ref<CacheSource>()
  // 重新盘点可以更新容量和明细，但清理回执仍独立保留，便于查看跳过与失败原因。
  const cleanup = shallowRef<CacheCleanupStatus>()
  const cleaning = ref(false)
  const cleanupFailure = ref('')
  const pendingCleanup = ref<string | null>(null)
  const preview = shallowRef<CacheCleanupPreview>()
  const previewFailure = ref('')
  let preparing: AbortController | undefined
  let manualRevision = 0
  let followedAutomatic: string | undefined
  const canStart = computed(() => !busy.value && scanId.value !== null && pendingCleanup.value === null)
  // 自动快照可能使确认中的清理预览失效，等对话框关闭再接管当前扫描。
  const automaticBlocked = computed(() => busy.value || preview.value !== undefined)
  // 零分配块也可能有符合条件的安全项目，使用候选数判断按钮资格。
  const canCleanSafe = computed(() => canStart.value && (summary.value?.safeItems ?? 0) > 0)
  const canPreviewSelected = computed(() => canStart.value && selected.size > 0)
  const canPreviewAll = computed(() => canStart.value && Boolean(summary.value?.safeItems || summary.value?.retainedItems))
  const canRetryCleanup = computed(() => !busy.value && pendingCleanup.value !== null && Boolean(cleanupFailure.value))

  function dismissPreview() {
    // 取消只撤销本地确认资格，不提交任何执行请求。
    preparing?.abort()
    preview.value = undefined
    previewFailure.value = ''
  }

  function resetScan(next: 'scanning' | 'unscanned') {
    // 新扫描还没有容量结果，清空旧页和勾选，避免把上一轮的编号当成当前条目。
    phase.value = next
    scanId.value = null
    status.value = undefined
    summary.value = undefined
    page.value = undefined
    memberPage.value = undefined
    offset.value = 0
    readFailure.value = undefined
    selected.clear()
    dismissPreview()
  }

  function showSnapshot(report: CacheStatus, snapshot: Awaited<ReturnType<typeof readSnapshot>>) {
    summary.value = snapshot.summary
    page.value = snapshot.page
    // 可见页就绪后再发布操作号，否则翻页或清理可能拿到尚未展示的快照。
    scanId.value = report.operationId
  }

  async function settled(bridge: CacheBridge, id: string) {
    let report = cacheValue(await bridge.status(id))
    while (report.phase === 'scanning') {
      status.value = report
      // 只有宿主实际计数才推进界面。没有总数时不计算百分比。
      await waitForPoll()
      report = cacheValue(await bridge.status(id))
    }
    return report
  }

  function notifyScan(report: CacheStatus, notifySuccess: boolean, background = false) {
    if (!notifySuccess && report.phase === 'complete') return
    const [type, message] = cacheScanNotice(report, t, { empty: summary.value?.items === 0, background })
    showNotification(type, title(), message)
  }

  async function refresh(bridge: CacheBridge, existingId?: string) {
    resetScan('scanning')
    try {
      const id = existingId ?? cacheValue(await bridge.scan()).operationId
      const report = await settled(bridge, id)
      status.value = report
      if (report.phase !== 'failed') showSnapshot(report, await readSnapshot(bridge, id, source.value))
      phase.value = report.phase
      notifyScan(report, existingId === undefined)
    } catch (cause) {
      phase.value = 'failed'
      const notice = t('cache.scan.requestFailed')
      showNotification('error', title(), expiredSnapshot(cause) ? notice : handledFailure('cache_scan', cause, notice))
    }
  }

  function reportAutomaticSnapshotFailure(id: string, cause: unknown) {
    // 宿主只保留最新扫描。正常淘汰旧编号不会改变可见的人工结果。
    followedAutomatic = id
    automaticSnapshotFailure.value = expiredSnapshot(cause) ? ''
      : handledFailure('cache_auto_status', cause, { notice: t('cache.automatic.statusFailed'), phase: 'snapshot' })
  }

  async function followAutomatic(request: AutomaticSnapshotRequest) {
    const { id, revision, signal } = request
    const newerManual = () => revision !== manualRevision
    if (automaticBlocked.value || newerManual() || [followedAutomatic, scanId.value].includes(id)) return
    try {
      const ready = await readAutomaticSnapshot(request, source.value)
      // 若盘点较旧或页面退出，迟到的后台结果不得替换人工结果。
      if (signal.aborted || (automaticBlocked.value && !newerManual())) return
      // 有较新人工操作时记下已读的旧编号，但跳过被弹窗临时阻塞的编号，下轮可再读。
      followedAutomatic = id
      if (newerManual()) return
      automaticSnapshotFailure.value = ''
      if (!ready) return
      resetScan('scanning')
      showSnapshot(ready.report, ready.snapshot)
      status.value = ready.report
      phase.value = ready.report.phase
      notifyScan(ready.report, !automaticObserver.automatic.value?.cleanId, true)
    } catch (cause) {
      if (signal.aborted || automaticBlocked.value || newerManual()) return
      reportAutomaticSnapshotFailure(id, cause)
    }
  }

  async function scan() {
    const bridge = window.ssmt4Desktop?.cache
    // 扫描、清理和翻页串行。用户主动扫描可放弃回执查询，以获得当前的磁盘状态。
    if (!bridge || busy.value) return
    busy.value = true
    manualRevision++
    // 主动重扫可以结束上一次手动清理的跟踪；后台替换快照不清理这份回执。
    pendingCleanup.value = null
    cleanup.value = undefined
    cleanupFailure.value = ''
    try { await refresh(bridge) } finally { busy.value = false }
  }

  async function setSource(next?: CacheSource) {
    const bridge = window.ssmt4Desktop?.cache
    if (!bridge || busy.value || next === source.value) return
    busy.value = true
    // 分类切换使尚在途中的后台快照作废，避免旧结果换回原分类的文件。
    manualRevision++
    // 保留失败通知，直到重新请求或切换范围确实成功。
    try {
      // 新范围的摘要与第一页同时就绪才切换，失败时不把旧页变成新范围的授权。
      const id = scanId.value
      const view = id ? await readSnapshot(bridge, id, next) : undefined
      if (view) ({ summary: summary.value, page: page.value } = view)
      source.value = next
      memberPage.value = undefined
      offset.value = 0
      selected.clear()
      dismissPreview()
      readFailure.value = undefined
    } catch (cause) {
      failRead(cause, () => setSource(next))
    } finally { busy.value = false }
  }

  function failRead(cause: unknown, retry: () => Promise<void>) {
    const expired = expiredSnapshot(cause)
    const notice = t(expired ? 'cache.scan.expired' : 'cache.scan.readFailed')
    readFailure.value = { text: expired ? notice : handledFailure('cache_page', cause, notice), retry: expired ? scan : retry }
  }

  function selectableRow(id: string) {
    const row = page.value?.items.find(item => item.id === id)
    return row?.selectable && (row.state === 'Safe' || row.state === 'Retained') ? row : undefined
  }

  async function readPage(next: number | null, rowId?: string) {
    const bridge = window.ssmt4Desktop?.cache
    const id = scanId.value
    if (!bridge || !id || busy.value || next === null) return
    if (rowId === undefined && next === offset.value) return
    busy.value = true
    // 成功前保留上一页和失败通知。
    try {
      if (rowId !== undefined) {
        if ((selectableRow(rowId)?.count ?? 0) < 2) return
        const cursor = { id: rowId, offset: next }
        memberPage.value = { ...cacheValue(await bridge.members(id, cursor)), ...cursor }
      } else {
        page.value = cacheValue(await bridge.page(id, next, ...scopeArgs(source.value)))
        offset.value = next
        memberPage.value = undefined
      }
      readFailure.value = undefined
    } catch (cause) {
      // 查询失败时保留原页和选择，刷新扫描才会废弃旧编号。
      failRead(cause, () => readPage(next, rowId))
    } finally { busy.value = false }
  }

  function notifyCleanup(report: CacheCleanupStatus, background = false) {
    const [type, message] = cacheCleanupNotice(report, t, background)
    showNotification(type, title(), message)
  }

  async function watchCleanup(bridge: CacheBridge, operationId: string) {
    let report = cacheValue(await bridge.cleanStatus(operationId))
    while (report.phase === 'cleaning') {
      cleanup.value = report
      await waitForPoll()
      report = cacheValue(await bridge.cleanStatus(operationId))
    }
    cleanup.value = report
    pendingCleanup.value = null
    cleanupFailure.value = ''
    cleaning.value = false
    notifyCleanup(report)
    // 结束回执保留在屏幕上。盘点已经由宿主启动，客户端只跟随指定编号读取。
    if (report.rescanId) await refresh(bridge, report.rescanId)
    else resetScan('unscanned')
  }

  async function runCleanup(bridge: CacheBridge, begin?: () => ReturnType<CacheBridge['cleanSafe']>) {
    busy.value = true
    cleaning.value = true
    try {
      if (begin) pendingCleanup.value = cacheValue(await begin()).operationId
      if (pendingCleanup.value) await watchCleanup(bridge, pendingCleanup.value)
    } catch (cause) {
      // 未取得启动回执时结果不确定，丢弃授权；已知执行号允许只续读状态。
      resetScan('unscanned')
      const polling = pendingCleanup.value !== null
      const message = cacheExpiryKey(cause) ?? (polling ? 'cache.cleanup.progressFailed' : 'cache.cleanup.unconfirmed')
      const notice = handledFailure(polling ? 'cache_cleanup_status' : 'cache_cleanup', cause, t(message))
      if (polling) cleanupFailure.value = notice
      else showNotification('warning', title(), notice)
    } finally { busy.value = false; cleaning.value = false }
  }

  function startCleanup(bridge: CacheBridge, begin: () => ReturnType<CacheBridge['cleanSafe']>) {
    // 发出变更前立即废弃旧盘点编号，同一个快照不能被页面重复提交。
    scanId.value = null
    memberPage.value = undefined
    manualRevision++
    selected.clear()
    cleanup.value = undefined
    dismissPreview()
    return runCleanup(bridge, begin)
  }

  async function cleanSafe() {
    const bridge = window.ssmt4Desktop?.cache, id = scanId.value
    if (bridge && id && canCleanSafe.value) {
      const scope = scopeArgs(source.value)
      await startCleanup(bridge, () => bridge.cleanSafe(id, ...scope))
    }
  }

  async function prepareCleanup(mode: CacheCleanupMode) {
    const bridge = window.ssmt4Desktop?.cache, id = scanId.value
    const available = mode === 'selected' ? canPreviewSelected.value : canPreviewAll.value
    if (!bridge || !id || !available) return
    dismissPreview()
    const attempt = new AbortController()
    preparing = attempt
    busy.value = true
    // 在绑定快照时冻结跨页勾选，全部未使用的范围由宿主自行盘定。
    const selection = mode === 'selected' ? [...selected] : []
    try {
      const ready = await buildPreview(bridge, { scanId: id, mode, source: source.value, ids: selection, signal: attempt.signal })
      if (!attempt.signal.aborted) preview.value = ready
    } catch (cause) {
      if (!attempt.signal.aborted) {
        previewFailure.value = handledFailure('cache_preview', cause, t(cacheExpiryKey(cause) ?? 'cache.cleanup.previewFailed'))
      }
    } finally { preparing = undefined; busy.value = false }
  }

  async function confirmCleanup() {
    const bridge = window.ssmt4Desktop?.cache, ready = preview.value
    if (!bridge || !canStart.value || !ready?.items) return
    // 预览号只确认一次；执行回执丢失时复用安全清理的失效及重扫处理。
    await startCleanup(bridge, () => bridge.cleanConfirm(ready.previewId, true))
  }

  async function retryCleanup() {
    const bridge = window.ssmt4Desktop?.cache
    // 只有收到过执行号才可以续读。启动请求的回执丢失时不重发变更。
    if (bridge && canRetryCleanup.value) await runCleanup(bridge)
  }

  function toggle(id: string, checked: boolean) {
    if (!canStart.value) return false
    // 合并行的代表编号不是批量选择；只有展开并实际列出的成员才能单独勾选。
    if (selectableRow(id)?.count !== 1 && !memberPage.value?.items.some(member => member.id === id)) return false
    if (!checked) return selected.delete(id)
    selected.add(id)
    return true
  }

  const automaticObserver = useCacheAutomaticStatus({ revision: () => manualRevision, follow: followAutomatic,
    notifyCleanup: report => notifyCleanup(report, true) })
  // 状态轮询成功不代表关联快照读取成功，两类失败分别保留并展示。
  const automaticFailure = computed(() => automaticObserver.automaticFailure.value || automaticSnapshotFailure.value)
  function retryAutomaticStatus() {
    if (automaticSnapshotFailure.value) followedAutomatic = undefined
    return automaticObserver.retryAutomaticStatus()
  }
  return { ...automaticObserver, automaticFailure, retryAutomaticStatus, phase, status, summary, page, memberPage, offset, busy, readFailure, selected, scanId, source,
    scan, setSource, readPage, toggle,
    cleanup, cleaning, cleanupFailure, canCleanSafe, canRetryCleanup, cleanSafe, retryCleanup,
    preview, previewFailure, canPreviewSelected, canPreviewAll, prepareCleanup, dismissPreview, confirmCleanup }
})
