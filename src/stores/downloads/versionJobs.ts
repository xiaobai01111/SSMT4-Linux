import { diagnosticSuffix, handledFailure, pollRecovered } from '@/diagnostics/operations'
import { defineStore } from 'pinia'
import { computed, ref, shallowReactive, shallowRef } from 'vue'
import { useUiText } from '@/composables/useUiText'
import { errorText, replyValue, type DownloadControl, type DownloadJob, type DownloadPage, type ProtonReply, type RemoteModTarget, type VersionKind } from '@/desktop/bridge'
import { downloadFailureText } from '@/features/downloads/notices'
import { showNotification, type FeedbackHandle } from '@/features/feedback/notifications'
import { activeDownloadJob } from '@/features/downloads/jobs'
import { versionLibrary } from '@/features/runtime/versionLibraries'
import { useDownloadLedger } from '@/stores/downloads/downloadLedger'

type Downloads = NonNullable<Window['ssmt4Desktop']>['downloads']
type CommandOptions = { submitted?: boolean, unavailable?: string }
const readError = 'download.failure.read'
const changeError = 'download.failure.change'
const clearError = 'download.history.clearFailed'

// 同一附件的点击共享界面忙碌状态。仅用公开选择项，实际入队去重由宿主事务保证。
function remoteKey({ game, task, workspace, provider, item, file }: RemoteModTarget) {
  return JSON.stringify([game, task, workspace, provider, item, file])
}

async function readSnapshot(bridge: Downloads, missing: Set<string>, unavailable: string) {
  const rows: DownloadJob[] = []
  let cursor: string | null = null
  // 活动列表是通知基线，不能只读第一页，否则排在后面的任务会被误判消失。
  do {
    const page: DownloadPage = await replyValue(bridge.list('active', cursor ?? undefined), unavailable)
    rows.push(...page.items)
    cursor = page.nextCursor
  } while (cursor !== null)
  const head = await replyValue(bridge.list('history'), unavailable)
  for (const job of rows) missing.delete(job.jobId)
  for (const job of head.items) missing.delete(job.jobId)
  // 先取有世代的首屏，再查在两份列表中消失的任务。此前若已清空，get 返回隐藏回执；
  // 此后才结束的旧任务即使 ID 落在首屏之外，也能凭这次新查询显示。
  for (const id of missing) rows.push(await replyValue(bridge.get(id), unavailable))
  return { rows, head }
}

export const useVersionJobsStore = defineStore('version-jobs', () => {
  // 只在根组件挂载后借用桌面桥；浏览器预览不创建定时器或通知。
  let host: Downloads | undefined
  const t = useUiText()
  const ledger = useDownloadLedger(t)
  // 控制按任务 ID 互斥；入队时还没有 ID，所以单独使用「类别 + 发行版」去重。
  const pending = shallowReactive(new Set<string>())
  const submitting = shallowReactive(new Set<string>())
  // 清空历史与任务变更都暂停读取，不能让旧首屏在写入期间回填账本。
  const clearRequest = shallowRef<Promise<boolean>>()
  const clearingHistory = computed(() => clearRequest.value !== undefined)
  const writes = computed(() => pending.size + submitting.size + Number(clearingHistory.value))
  const canClearHistory = computed(() => !writes.value && ledger.history.value.length > 0)
  // 命令回执无世代；若下一轮首屏发现清空，用更新的 get 确认这些行是否仍应展示。
  const reconcile = new Set<string>()
  const loading = ref(false)
  let readNotice: { reason: string, handle: FeedbackHandle } | undefined
  // revision 废弃写入前的查询，session 还会阻止关闭窗口后的命令占用新窗口状态。
  let visible = false, revision = 0, session = 0
  let timer: number | undefined

  function schedule() {
    clearTimeout(timer)
    if (!host || writes.value) return
    // 已稳定暂停的后台队列由显式操作、返回下载中心或窗口重新获焦唤醒。
    if (!visible && !ledger.active.value.some(job => job.phase !== 'paused')) return
    timer = window.setTimeout(() => void observe(), 600)
  }

  async function sample(bridge: Downloads, stamp: number, older: boolean) {
    const cursor = older ? ledger.historyCursor.value : null
    const unavailable = t(readError)
    // 翻页只追加历史，不把以前的安装当成本轮完成，也不改变活动通知基线。
    if (cursor) {
      const page = await replyValue(bridge.list('history', cursor), unavailable)
      if (stamp !== revision || ledger.mergeHistory(page, true)) return
    }
    // 仅查询上次活动和待对账的编号；活动任务可能在两次列表读取之间结束。
    const missing = new Set(reconcile)
    for (const job of ledger.active.value) missing.add(job.jobId)
    const { rows, head } = await readSnapshot(bridge, missing, unavailable)
    if (stamp !== revision || !ledger.mergeHistory(head, false)) return
    for (const job of rows) ledger.mergeJob(job, 'active')
    reconcile.clear()
  }

  function clearReadNotice() {
    const notice = readNotice
    // 先解绑句柄与去重原因；关闭后下一次读取故障才能重新发布。
    readNotice = undefined
    return notice?.handle.close()
  }

  function reportReadFailure(cause: unknown) {
    const unavailable = t(readError)
    const reason = errorText(cause, unavailable)
    const message = handledFailure('downloads_list', cause, { notice: downloadFailureText(cause, unavailable, t), polling: true })
    // 主窗口只保留一个全局读取错误；诊断号换代不会让轮询重新弹窗。
    const key = reason.replace(diagnosticSuffix, '')
    if (readNotice?.reason === key) return
    clearReadNotice()
    const handle = showNotification('error', t('download.title'), {
      text: message, windowScope: true,
      action: { label: t('download.action.retry'), run: refresh, disabled: () => loading.value || Boolean(writes.value) },
    })
    readNotice = { reason: key, handle }
  }

  async function observe(older = false) {
    if (!host || loading.value || writes.value) return
    clearTimeout(timer)
    const stamp = revision
    loading.value = true
    try {
      await sample(host, stamp, older)
      if (stamp === revision) { clearReadNotice(); pollRecovered('downloads_list') }
    } catch (cause) {
      // 一轮中任一页出错都保留上轮完整快照，不用全零读数或空列表覆盖它。
      if (stamp === revision) reportReadFailure(cause)
    } finally {
      loading.value = false
      // 命令或窗口生命周期使整轮读取失效；等旧 IPC 结束才启动替代查询。
      if (stamp !== revision) void observe()
      else schedule()
    }
  }

  function refresh() {
    // 用户显式重试后再公布新回执，焦点恢复也使用同一路径。
    return observe()
  }

  async function persistClear(bridge: Downloads, owner: number) {
    try {
      await replyValue(bridge.clearHistory(), t(clearError))
      if (owner !== session) return false
      // 展示历史只在事务成功后失效，不关闭活动卡片，也不重置安装列表的刷新计数。
      ledger.resetHistory()
      reconcile.clear()
      return true
    } catch (cause) {
      if (owner === session) {
        const message = handledFailure('downloads_clear', cause, downloadFailureText(cause, t(clearError), t))
        showNotification('error', t('download.history.clear'), message)
      }
      return false
    }
  }

  async function clearHistory() {
    if (!host || !canClearHistory.value) return false
    revision++
    const request = persistClear(host, session)
    clearRequest.value = request
    try { return await request }
    finally {
      // 旧窗口迟到的回执不能解锁新窗口；成功或失败均按真实宿主状态继续轮询。
      if (clearRequest.value === request) {
        clearRequest.value = undefined
        void observe()
      }
    }
  }

  // 任务回执与正在提交的键一律使用持久类别，公共组件 ID 只发送给原生入口。
  function isSubmitted(storage: string, releaseId: string) {
    if (submitting.has(`${storage}:${releaseId}`)) return true
    return ledger.active.value.some(job => job.kind === storage && 'releaseId' in job && job.releaseId === releaseId)
  }

  function submit(key: string, send: (bridge: Downloads) => Promise<ProtonReply<DownloadJob>>, unavailable?: string) {
    const bridge = host
    // 尚无任务号时只锁本次提交；已入队后的重复请求由各来源各自判定。
    if (!bridge || submitting.has(key)) return
    return command(key, () => send(bridge), { submitted: true, unavailable })
  }

  function enqueue(kind: VersionKind, releaseId: string) {
    const component = versionLibrary(kind)
    if (component && !isSubmitted(component.storage, releaseId)) {
      return submit(`${component.storage}:${releaseId}`, bridge => bridge.enqueue(kind, releaseId))
    }
  }

  function enqueueLoaderRelease(source: string, version: string) {
    const releaseId = `${source}:${version}`
    if (!isSubmitted('migoto', releaseId)) {
      return submit(`migoto:${releaseId}`, bridge => bridge.enqueueLoaderRelease(source, version), 'migoto.download.failed')
    }
  }

  function enqueueRemoteMod(...args: Parameters<Downloads['enqueueRemoteMod']>) {
    const [game, task, workspace, provider, item, file] = args
    const key = remoteKey({ game, task, workspace, provider, item, file })
    const active = ledger.active.value.find(job => job.kind === 'remoteMod' && 'remoteMod' in job
      && job.remoteMod && remoteKey(job.remoteMod) === key)
    // 密钥与临时许可不参与去重，也不能进入可枚举的 Pinia 状态。
    if (active || submitting.has(key)) return active
    if (!host) return void showNotification('error', t('download.title'), t('mods.remote.downloadFailed'))
    return submit(key, bridge => bridge.enqueueRemoteMod(...args), 'mods.remote.downloadFailed')
  }

  function enqueueGame(gameId: string, channel: string, quality: string) {
    return submit(`game:${gameId}`, bridge => bridge.enqueueGame(gameId, channel, quality), 'download.failure.enqueueGame')
  }

  function enqueueLauncherInstaller(gameId: string, jobId: string) {
    if (!host?.enqueueLauncherInstaller) return
    return submit(`launcherInstaller:${gameId}:${jobId}`, bridge => bridge.enqueueLauncherInstaller(gameId, jobId),
      'game.launch.prefixLauncher.downloadFailed')
  }

  function confirmInstaller(jobId: string, runtimeKey: string) {
    const bridge = host
    if (!bridge || pending.has(jobId)) return
    return command(jobId, () => bridge.confirmInstaller(jobId, runtimeKey), { unavailable: 'download.installer.runFailed' })
  }

  function control(op: DownloadControl, jobId: string) {
    const bridge = host
    if (!bridge || pending.has(jobId)) return
    return command(jobId, () => bridge[op](jobId))
  }

  async function receiveCommand(owner: number, send: () => Promise<ProtonReply<DownloadJob>>, options: CommandOptions) {
    // 确认清空前已有命令会禁用按钮；确认后发起的控制保留其顺序，不静默丢弃。
    if (clearRequest.value) await clearRequest.value
    if (owner !== session) return
    const job = await replyValue(send(), t(options.unavailable ?? changeError))
    if (owner !== session) return
    ledger.mergeJob(job, options.submitted ? 'submitted' : 'control')
    if (!activeDownloadJob(job) && !job.historyCleared) reconcile.add(job.jobId)
    return job
  }

  async function command(key: string, send: () => Promise<ProtonReply<DownloadJob>>, options: CommandOptions = {}) {
    const waiting = options.submitted ? submitting : pending
    const owner = session
    waiting.add(key)
    // 先使正在飞行的列表失效，两次针对不同行的命令则可各自归并成功回执。
    revision++
    try {
      return await receiveCommand(owner, send, options)
    } catch (cause) {
      // 例如点击取消时已经开始安装；提示冲突，后台重查而不乐观改写状态。
      if (owner !== session) return
      const message = handledFailure('downloads_change', cause, {
        notice: downloadFailureText(cause, t(options.unavailable ?? changeError), t), taskId: options.submitted ? undefined : key,
      })
      return void showNotification('error', t('download.title'), message)
    } finally {
      // 窗口不同代的命令不能删除新窗口的待处理标记，路由切换则保留同一代。
      if (owner === session) {
        waiting.delete(key)
        void observe()
      }
    }
  }

  function restore() {
    if (host) return
    host = window.ssmt4Desktop?.downloads
    if (!host) return
    // 页面不在场时其他窗口也可能下单；重新获得焦点时读取宿主而不是重放动作。
    window.addEventListener('focus', refresh)
    void observe()
  }

  function setVisible(value: boolean) {
    visible = value
    if (value) void observe()
    else schedule()
  }

  function stop() {
    // 这里只撤销窗口订阅；没有发送暂停或取消，宿主工作和持久历史继续存在。
    host = undefined
    visible = false
    revision++
    session++
    clearTimeout(timer)
    clearReadNotice()
    window.removeEventListener('focus', refresh)
    submitting.clear()
    pending.clear()
    clearRequest.value = undefined
    reconcile.clear()
    ledger.clear()
  }

  return {
    active: ledger.active, history: ledger.history, historyCursor: ledger.historyCursor, completed: ledger.completed,
    migotoPublications: ledger.migotoPublications,
    enqueueRemoteMod, completedRemoteMods: ledger.completedRemoteMods,
    pending, loading, refresh, setVisible, loadMore: () => observe(true), control, enqueue, enqueueLoaderRelease, isSubmitted,
    enqueueGame, enqueueLauncherInstaller, confirmInstaller, clearHistory, clearingHistory, canClearHistory, restore, stop,
  }
})
