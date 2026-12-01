import type { ProtonReply } from '../../desktop/bridge'

// 未知归属独立计入容量，不增加一个业务来源。
export const cacheSources = {
  download: 'cache.source.download', game_install: 'cache.source.gameInstall', proton: 'cache.source.proton', resource_updater: 'cache.source.resourceUpdater',
  logs: 'cache.source.logs',
} as const
export type CacheSource = keyof typeof cacheSources
export const cacheScopeLabel = (source?: CacheSource) => source ? cacheSources[source] : 'cache.source.all'
// 安全与保留项可进入相应预览；未知或恢复中的项目不能由页面推断为可清理。
export type CacheState = 'Safe' | 'Retained' | 'InUse' | 'RecoveryRequired' | 'Unknown'
export type ScanPhase = 'scanning' | 'complete' | 'partial' | 'failed'
export type CacheCapacityReason = CacheState | 'Partial'

// 宿主按已生效策略和当前实测分配量给出目标，未知范围只能提示局部超额。
export interface CacheCapacity {
  limit: string
  over: string
  protected: string
  reasons: CacheCapacityReason[]
}

export interface CacheAutomaticStatus {
  enabled: boolean
  phase: 'idle' | 'scanning' | 'cleaning' | 'complete' | 'failed'
  operationId: string | null
  scanId: string | null
  // 纯盘点也有操作号；只在实际登记清理批次后才能读取清理进度和分页明细。
  cleanId: string | null
  triggers: (Exclude<CacheSource, 'logs'> | 'startup')[]
  issue: string | null
}

// 扫描阶段提供已检查的任务目录数。详细错误可能截断，总数仍可用于提醒用户。
export interface CacheStatus {
  operationId: string
  phase: ScanPhase
  processed: number
  issues: string[]
  issueCodes?: (string | null)[]
  issueCount: number
}

// 执行和随后的重新盘点各有独立编号，刷新统计时仍保留本次清理回执。
export interface CacheCleanupStatus {
  operationId: string
  phase: 'cleaning' | 'complete' | 'failed'
  total: number
  processed: number
  deleted: number
  skipped: number
  failed: number
  issues: string[]
  issueDetails?: CacheCleanupIssue[]
  issueCount: number
  rescanId: string | null
}

export type CacheCleanupOutcome = 'deleted' | 'skipped' | 'failed'

type CacheReason = { reasonCode?: string, reasonParams?: Record<string, string> }
type CacheCleanupIssue = Pick<CacheCleanupItem, 'id' | 'code' | 'reason' | 'reasonCode' | 'reasonParams'> | null

// 序号和来源绑定执行时的快照。清理后重扫即使换号，旧明细的身份仍然不变。
export interface CacheCleanupItem extends CacheReason {
  id: string
  source: CacheSource
  taskId: string | null
  outcome: CacheCleanupOutcome
  code: string
  reason: string
}

// 清理分页沿用执行号，而不是重扫生成的操作号；空游标表示已经读尽。
export interface CacheCleanupPage { operationId: string, items: CacheCleanupItem[], next: number | null }

// 分配字节使用十进制文本，任务数量、目录数与分页位置才使用 JS 数字。
export interface CacheSourceSize { source: CacheSource, files: number, allocated: string }
export interface CacheSummary {
  items: number
  // 分页使用折叠后的行数；文件、条目与清理统计仍按原始快照计算。
  displayRows: number
  files: number
  // 单独计数允许零字节的安全和保留项进入正确的清理范围。
  safeItems: number
  retainedItems: number
  allocated: string
  estimated: string
  safe: string
  retained: string
  inUse: string
  recoveryRequired: string
  unknown: string
  shared: string
  capacity: CacheCapacity
  sources: CacheSourceSize[]
}

export type CacheCleanupMode = 'selected' | 'allUnused'

// 加入一批条目后旧预览号即失效，确认必须使用最后一次返回的编号。
export interface CacheCleanupPreview {
  previewId: string
  projects: number
  items: number
  files: number
  // 确认前同时展示全部估算与仍在保留期内的子集，零块不隐藏数量。
  estimated: string
  retained: string
  retainedItems: number
}

// 同一任务的页边界可能截断组，但每行保留完整组的计量和稳定编号。
export interface CacheItem {
  id: string
  count: number
  source: CacheSource | null
  taskId: string | null
  label: string
  name: string
  gameDownloadBlock: boolean
  groupId: string
  groupFiles: number
  groupAllocated: string
  state: CacheState
  selectable: boolean
  reason: string
  reasonCode?: string
  allocated: string
  estimated: string
  shared: boolean
  directory: boolean
  // 业务已释放且无其它引用时单独提示，删除资格仍由 state / selectable 表示。
  orphaned: boolean
}

export interface CachePage { items: CacheItem[], next: number | null }
// 成员页只传可选择的原始编号和各自占用，不把磁盘路径交给渲染进程。
export interface CacheMemberPage { items: { id: string, allocated: string }[], next: number | null }
export interface CachePolicy { enabled: boolean, limitGiB: number, retentionDays: number, onStartup: boolean }
type ActivePolicy = { active: CachePolicy | null, activeIssue: string | null }
type SavedPolicy = ActivePolicy & { saved: CachePolicy }
// 单个缓存字段损坏时才附带可提交的默认草稿，普通读取异常按 RPC 故障处理。
export type CachePolicySnapshot = SavedPolicy | (ActivePolicy & { saved: null, savedIssue: string, defaults: CachePolicy })

// 缓存条目编号只在所属快照中有效。页面拿不到能够清理磁盘的路径。
export interface CacheBridge {
  scan: () => Promise<ProtonReply<{ operationId: string }>>
  status: (id: string) => Promise<ProtonReply<CacheStatus>>
  summary: (id: string, source?: CacheSource) => Promise<ProtonReply<CacheSummary>>
  page: (id: string, offset: number, source?: CacheSource) => Promise<ProtonReply<CachePage>>
  members: (scanId: string, cursor: { id: string, offset: number }) => Promise<ProtonReply<CacheMemberPage>>
  policy: () => Promise<ProtonReply<CachePolicySnapshot>>
  savePolicy: (policy: CachePolicy) => Promise<ProtonReply<SavedPolicy>>
  cleanSafe: (scanId: string, source?: CacheSource) => Promise<ProtonReply<{ operationId: string }>>
  cleanStatus: (operationId: string) => Promise<ProtonReply<CacheCleanupStatus>>
  cleanPage: (operationId: string, offset: number) => Promise<ProtonReply<CacheCleanupPage>>
  preview: (scanId: string, mode: CacheCleanupMode, source?: CacheSource) => Promise<ProtonReply<CacheCleanupPreview>>
  previewAdd: (previewId: string, ids: string[]) => Promise<ProtonReply<CacheCleanupPreview>>
  cleanConfirm: (previewId: string, confirmed: boolean) => Promise<ProtonReply<{ operationId: string }>>
  autoStatus: () => Promise<ProtonReply<CacheAutomaticStatus>>
}

export function cacheValue<T>(reply: ProtonReply<T>): T {
  // 传递完整失败回执，保留宿主的结构化诊断号。
  if (!reply) throw new Error('CACHE_MISSING_REPLY')
  if ('error' in reply) throw reply
  return reply.value
}

// 过期回执要求丢弃相应的授权或句柄，不应按普通连接中断继续原操作。
export function cacheExpiryKey(cause: unknown) {
  if (!cause || typeof cause !== 'object' || !('errorCode' in cause)) return
  switch (cause.errorCode) {
    case 'CACHE_SCAN_EXPIRED': return 'cache.scan.expired'
    case 'CACHE_PREVIEW_EXPIRED': return 'cache.cleanup.previewExpired'
    case 'CACHE_CLEANUP_EXPIRED': return 'cache.cleanup.expired'
  }
}

type Translate = (key: string, params?: Record<string, string | number>) => string

export function translateCacheReason({ reasonCode, reasonParams }: CacheReason, t: Translate) {
  if (!reasonCode) return
  // 复核原因可能再带一层内置说明；不能识别时仍沿用宿主给出的原因参数。
  const detailCode = reasonCode === 'cache.reason.keptAfterVerification' ? reasonParams?.detailCode : undefined
  if (detailCode) {
    const detail = t(detailCode)
    if (detail !== detailCode) reasonParams = { ...reasonParams, reason: detail }
  }
  const text = t(reasonCode, reasonParams)
  if (text !== reasonCode) return text
}

export function formatCleanupReason(item: Pick<CacheCleanupItem, 'code' | 'reason' | 'reasonCode' | 'reasonParams'>, t: Translate) {
  const localized = translateCacheReason(item, t)
  if (localized !== undefined) return localized
  switch (item.code) {
    case 'CACHE_DELETED': return t('cache.cleanup.deleted')
    case 'CACHE_ABSENT': return t('cache.cleanup.absent')
    default: return item.reason
  }
}

export function cleanupIssueMessages(report: Pick<CacheCleanupStatus, 'issues' | 'issueDetails'>, t: Translate, scope: 'item' | 'batch') {
  // 项目级原因由明细承载，批次通知只收没有明细归属的问题，避免重复显示。
  const messages: string[] = []
  report.issues.forEach((raw, index) => {
    const detail = report.issueDetails?.[index]
    if (!detail && scope === 'batch') messages.push(raw)
    if (detail && scope === 'item') messages.push(t('cache.cleanup.itemIssue', { id: detail.id, reason: formatCleanupReason(detail, t) }))
  })
  return messages
}

type CacheNotice = ['success' | 'warning' | 'error', string]

function scanFailureNotice(report: CacheStatus, t: Translate, empty: boolean): CacheNotice {
  const partial = report.phase === 'partial'
  const notice = t(partial ? 'cache.scan.partial' : 'cache.scan.failed')
  // 原因码和原文按位置对应；不可本地化的系统错误仍按原文展示。
  const issues = report.issues.map((issue, index) =>
    translateCacheReason({ reasonCode: report.issueCodes?.[index] ?? undefined }, t) ?? issue)
  if (report.issueCount) issues.unshift(t('cache.scan.issueCount', { n: report.issueCount }))
  if (partial && empty) issues.unshift(t('cache.scan.emptyPartial'))
  if (report.issueCount > report.issues.length) issues.push(t('cache.scan.partialIssues'))
  return [partial ? 'warning' : 'error', [`${notice} [诊断 ${report.operationId}]`, ...issues].join('\n')]
}

export function cacheScanNotice(report: CacheStatus, t: Translate, { empty, background }: { empty: boolean, background: boolean }): CacheNotice {
  if (report.phase !== 'complete') return scanFailureNotice(report, t, empty)
  // 只有完整盘点才能把空页解释为当前范围确实没有项目。
  const message = t(background ? 'cache.automatic.complete' : 'cache.scan.complete')
  return ['success', empty ? `${message}\n${t('cache.scan.empty')}` : message]
}

const cleanupNoticeKey = {
  error: 'cache.cleanup.failed', warning: 'cache.cleanup.partial', success: 'cache.cleanup.complete',
}

export function cacheCleanupNotice(report: CacheCleanupStatus, t: Translate, background: boolean): CacheNotice {
  // 完成执行不代表全部删除成功；这种终态仍有单独的告警和诊断号。
  const type = report.phase === 'failed' ? 'error' : report.failed ? 'warning' : 'success'
  const label = t(cleanupNoticeKey[type])
  const message = type === 'success' ? label : `${label} [诊断 ${report.operationId}]`
  const issues = cleanupIssueMessages(report, t, 'batch')
  // 仅手动清理缺少宿主重扫号时，用户才需要主动刷新占用。
  if (!background && !report.rescanId) issues.push(t('cache.cleanup.rescan'))
  return [type, [message, ...issues].join('\n')]
}

const byteUnits = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB']

export function formatCacheBytes(value: string) {
  const bytes = BigInt(value)
  if (bytes < 1024n) return `${bytes} B`
  let factor = 1024n
  let unit = 1
  while (unit < byteUnits.length - 1 && bytes >= factor * 1024n) {
    factor *= 1024n
    unit++
  }
  // 先用整数完成舍入，只有已经缩放到单位内的数值才转成 JS 数字。
  const tenths = (bytes * 10n + factor / 2n) / factor
  return `${(Number(tenths) / 10).toLocaleString()} ${byteUnits[unit]}`
}

export function cachePortion(value: string, total: string) {
  // 只对已确认的总占用计算比例，来源以外的空间不会分摊给其他类别。
  const size = BigInt(total)
  return size ? Number(BigInt(value) * 1000n / size) / 10 : 0
}
