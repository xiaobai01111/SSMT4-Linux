import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import type { MetadataBrowserOfflineResult } from '@/desktop/metadata'
import { isResourceBusy } from '@/shared/metadata-status'
import { browserSourceDigest, isBrowserSourceWaiting } from './recoveryBrowserSource'

export type RecoveryGroupId = 'core' | 'config' | 'games' | 'components' | 'browser' | 'other'
export type RecoveryIcon = 'shield' | 'settings' | 'grid' | 'cpu' | 'link' | 'box'
export type ConsistencyState = 'healthy' | 'attention' | 'waiting' | 'pendingPlan' | 'partialPrivate' | 'empty'

export interface RecoveryHealthSummary {
  totalCount: number
  protectedCount: number
  consistentCount: number
  attentionCount: number
  waitingCount: number
  excludedCount: number
  consistency: ConsistencyState
  latestCheckAt: number | null
  latestCheckSource: 'started' | 'closed' | null
}

export interface RecoveryAttentionEntry {
  item: MetadataItem
  groupId: RecoveryGroupId
  groupTitleKey: string
  severity: number
}

export interface BrowserCheckReceipt {
  outcome: MetadataBrowserOfflineResult['outcome']
  targets: MetadataItem[]
  counts?: { consistent: number, decisions: number, unresolved: number }
}

const nonDecisionStates: Partial<Record<MetadataItem['state'], true>> = {
  unavailable: true, 'runtime-pending': true, excluded: true, consistent: true,
}

// 只有写入方向明确、或不带原因和回执的一致项，才算在本轮完成读取。
function verifiedBrowserResult(item: MetadataItem) {
  if (item.receiptState) return
  if (item.state === 'consistent' && !item.reason) return 'consistent'
  if (!Object.hasOwn(nonDecisionStates, item.state) && item.actions.some(action => action === 'accept' || action === 'restore')) return 'decisions'
}

export function browserCheckReceipt(targets: MetadataItem[], result: MetadataBrowserOfflineResult): BrowserCheckReceipt {
  if (!('report' in result)) return { outcome: result.outcome, targets }
  const remaining = new Set(targets.map(item => `${item.kind}/${item.key}`))
  const counts = { consistent: 0, decisions: 0, unresolved: 0 }
  for (const item of result.report.items) {
    const key = `${item.kind}/${item.key}`
    if (!remaining.has(key)) continue
    const verified = verifiedBrowserResult(item)
    if (verified) counts[verified] += Number(remaining.delete(key))
  }
  // 未返回的旧项目不能因为消失在报告中就算作已核验。
  counts.unresolved = remaining.size
  return { outcome: result.outcome, targets, counts }
}

export interface RecoveryKindCluster {
  kind: string
  items: MetadataItem[]
  attentionCount: number
  waitingCount: number
}

export interface RecoveryGroup {
  id: RecoveryGroupId
  titleKey: string
  icon: RecoveryIcon
  items: MetadataItem[]
  clusters: RecoveryKindCluster[]
  attentionCount: number
  waitingCount: number
}

interface RecoveryInventory {
  groups: RecoveryGroup[]
  pendingBrowserSources: string[]
  browserSources: Map<string, Set<string>>
}

interface GroupSpec {
  id: RecoveryGroupId
  titleKey: string
  icon: RecoveryIcon
}

// 业务大类按稳定顺序展示，避免用户在切换选择或复查时卡片顺序跳变。
const groupSpecs: readonly GroupSpec[] = [
  { id: 'core', titleKey: 'dataRecovery.group.core', icon: 'shield' },
  { id: 'config', titleKey: 'dataRecovery.group.config', icon: 'settings' },
  { id: 'games', titleKey: 'dataRecovery.group.games', icon: 'grid' },
  { id: 'components', titleKey: 'dataRecovery.group.components', icon: 'cpu' },
  { id: 'browser', titleKey: 'dataRecovery.group.browser', icon: 'link' },
  { id: 'other', titleKey: 'dataRecovery.group.other', icon: 'box' },
]

// 键名经驼峰化后统一映射到所属大类，兼容短横线与下划线命名。
const kindToGroup: Record<string, RecoveryGroupId> = {
  // 核心存储、恢复库与运行态记录。
  layout: 'core',
  database: 'core',
  metadata: 'core',
  session: 'core',
  runtime: 'core',
  // 全局配置、凭据与资源清单来源。
  configGlobal: 'config',
  config: 'config',
  credential: 'config',
  logStorage: 'config',
  programSources: 'config',
  resourceManifests: 'config',
  resource: 'config',
  // 游戏安装本体、配置、启动方案与维护档案。
  installedGame: 'games',
  configGame: 'games',
  configHomeGames: 'games',
  gameConfigFile: 'games',
  gameDirectoryImports: 'games',
  gameLaunchProfiles: 'games',
  localGamePackage: 'games',
  maintenanceHistory: 'games',
  // 运行库组件及 3DMigoto 导入器配置。
  installedComponent: 'components',
  protonImports: 'components',
  migotoGlobal: 'components',
  migotoImporterOptions: 'components',
  // 浏览器用户数据及下载历史可见性。
  browserBookmarks: 'browser',
  browserDraft: 'browser',
  browserModPreferences: 'browser',
  browser: 'browser',
  downloadHistory: 'browser',
  downloadHistoryState: 'browser',
}

// 与数据恢复文案键保持一致，将 kebab/snake 统一转为 camelCase。
export function normalizeRecoveryKind(kind: string) {
  return kind.replace(/[-_]([a-z])/g, (_, char: string) => char.toUpperCase())
}

export function needsOriginalGameSite(item: MetadataItem) {
  return item.kind === 'installed-game' && (item.reason === 'dataRecovery.reason.gameVolume'
    || item.reason === 'dataRecovery.reason.gameDirectory' || item.reason === 'dataRecovery.reason.gameReceipt'
    || item.reason === 'dataRecovery.reason.gameCacheDirectory')
}

// 未观测来源和资源锁另行计数，不是需要恢复的异常。
export function itemNeedsAttention(item: MetadataItem) {
  return !!item.receiptState || (item.state !== 'consistent' && item.state !== 'excluded'
    && !isResourceBusy(item) && !isBrowserSourceWaiting(item))
}

// 未登记的新类别归入“其他项目”，保证新协议字段不会在界面丢失。
export function resolveGroupId(kind: string): RecoveryGroupId {
  const normalized = normalizeRecoveryKind(kind)
  if (!Object.hasOwn(kindToGroup, normalized)) return 'other'
  return kindToGroup[normalized] ?? 'other'
}

function clusterByKind(items: MetadataItem[]): RecoveryKindCluster[] {
  const buckets = new Map<string, RecoveryKindCluster>()
  for (const item of items) {
    let cluster = buckets.get(item.kind)
    if (!cluster) {
      cluster = { kind: item.kind, items: [], attentionCount: 0, waitingCount: 0 }
      buckets.set(item.kind, cluster)
    }
    cluster.items.push(item)
    if (isResourceBusy(item) || isBrowserSourceWaiting(item)) cluster.waitingCount += 1
    else if (itemNeedsAttention(item)) cluster.attentionCount += 1
  }
  // 类内将含异常的子类型排在前面，全一致的子类型收拢在后方便于折叠查看。
  return [...buckets.values()].sort((left, right) => Number(right.attentionCount > 0) - Number(left.attentionCount > 0))
}

// 来源级缺测没有逐项身份；保留来源标识诊断，不混入可同步清单。
function isUnobservedBrowserSource(item: MetadataItem) {
  return item.kind === 'browser' && item.state === 'runtime-pending' && item.generation === 0
    && !item.receiptState && !item.receiptGroup && !item.actions.length
}

function addWaitingSource(sources: Map<string, Set<string>>, item: MetadataItem) {
  if (item.state !== 'runtime-pending') return
  const digest = browserSourceDigest(item)
  if (!digest) return
  // 同一来源的不同 Chromium 记录共用一次读回，但技术详情仍展示各角色。
  const kinds = sources.get(digest)
  if (kinds) kinds.add(item.kind)
  else sources.set(digest, new Set([item.kind]))
}

function buildGroup(spec: GroupSpec, items: MetadataItem[]): RecoveryGroup {
  const clusters = clusterByKind(items)
  // 大类计数复用子类分类，同一等待项不会落入关注总数。
  let attentionCount = 0, waitingCount = 0
  for (const cluster of clusters) {
    attentionCount += cluster.attentionCount
    waitingCount += cluster.waitingCount
  }
  return { ...spec, items, clusters, attentionCount, waitingCount }
}

export function buildRecoveryGroups(items: MetadataItem[]) {
  const pendingBrowserSources: string[] = []
  const browserSources = new Map<string, Set<string>>()
  const partitioned: Record<RecoveryGroupId, MetadataItem[]> = {
    core: [], config: [], games: [], components: [], browser: [], other: [],
  }
  for (const item of items) {
    if (isUnobservedBrowserSource(item)) {
      pendingBrowserSources.push(item.key)
      continue
    }
    addWaitingSource(browserSources, item)
    // 启动后尚未复查时，缓存报告仍可能把凭据写成「无法校验」。
    const displayed = item.kind === 'credential' && item.state !== 'excluded'
      ? { ...item, state: 'excluded', reason: 'dataRecovery.reason.credentialExcluded' }
      : item
    partitioned[resolveGroupId(item.kind)].push(displayed)
  }
  const groups: RecoveryGroup[] = []
  for (const spec of groupSpecs) {
    const groupItems = partitioned[spec.id]
    if (groupItems.length) groups.push(buildGroup(spec, groupItems))
  }
  return { groups, pendingBrowserSources, browserSources }
}

// 默认展开有异常或等待资源的子组；全一致组折叠后可一次打开查看条目。
export function buildDefaultExpansion(groups: RecoveryGroup[]) {
  const expandedGroups: Record<string, boolean> = {}
  const expandedClusters: Record<string, boolean> = {}
  for (const group of groups) {
    const hasUnverified = group.attentionCount + group.waitingCount > 0
    expandedGroups[group.id] = hasUnverified
    for (const cluster of group.clusters) {
      expandedClusters[cluster.kind] = !hasUnverified || cluster.attentionCount + cluster.waitingCount > 0
    }
  }
  return { groups: expandedGroups, clusters: expandedClusters }
}

const statePriority: Record<string, number> = {
  corrupted: 4, missing: 4, unavailable: 3, changed: 2, added: 2, 'runtime-pending': 1,
}

// 按破坏性与待确认优先级排序，让严重损坏、缺失与冲突始终排在异常中心顶部。
function attentionSeverity(item: MetadataItem) {
  if (item.receiptState === 'conflict') return 5
  if (item.receiptState === 'unavailable' || item.receiptState === 'awaitingCheck') return 4
  return statePriority[item.state] ?? 1
}

// 关注条目保留所属分组和严重程度，供异常中心跳回原始明细。
function groupAttentionEntries(group: RecoveryGroup): RecoveryAttentionEntry[] {
  return group.items
    .filter(itemNeedsAttention)
    .map(item => ({ item, groupId: group.id, groupTitleKey: group.titleKey, severity: attentionSeverity(item) }))
}

// 从已归一化的分组提取待处理异常，保证与受保护项目表的统计口径完全一致。
export function collectAttentionEntries(groups: RecoveryGroup[]): RecoveryAttentionEntry[] {
  return groups.flatMap(groupAttentionEntries).sort((left, right) => right.severity - left.severity)
}

// 宿主启停校验时间以 Unix 秒记录，展示前统一换算为毫秒时间戳。
function resolveLatestCheck(report: MetadataStatus): Pick<RecoveryHealthSummary, 'latestCheckAt' | 'latestCheckSource'> {
  const { startedAt, closedAt } = report
  if (startedAt != null && (closedAt == null || startedAt >= closedAt)) {
    return { latestCheckAt: startedAt * 1000, latestCheckSource: 'started' }
  }
  if (closedAt != null) return { latestCheckAt: closedAt * 1000, latestCheckSource: 'closed' }
  return { latestCheckAt: null, latestCheckSource: null }
}

// 待办、重建预览与异常条目都会降低数据健康度，不能仅凭普通运行模式判定一致。
function resolveConsistency(
  report: MetadataStatus,
  metrics: { protectedCount: number, attentionCount: number, waitingCount: number, settledPartial: boolean },
): ConsistencyState {
  if (report.pending) return 'pendingPlan'
  if (metrics.attentionCount > 0 || report.rebuild || report.browserProfileRebuild || report.mode === 'recovery') return 'attention'
  if (metrics.waitingCount > 0) return 'waiting'
  if (metrics.settledPartial) return 'partialPrivate'
  return metrics.protectedCount > 0 ? 'healthy' : 'empty'
}

// 汇总数据健康指标，严格区分“应用运行模式”与“数据一致性状态”。
export function summarizeRecoveryHealth(report: MetadataStatus, { groups, pendingBrowserSources, browserSources }: RecoveryInventory, settledPartial: boolean): RecoveryHealthSummary {
  const items = groups.flatMap(group => group.items)
  const excludedCount = items.filter(item => item.state === 'excluded').length
  const protectedCount = items.length - excludedCount
  // 排除项不计入正常一致数，避免把“不纳入恢复”误报为已通过校验。
  const consistentCount = items.filter(item => item.state === 'consistent' && !item.receiptState).length
  const attentionCount = groups.reduce((sum, group) => sum + group.attentionCount, 0)
  const waitingCount = items.reduce((sum, item) => sum + Number(isResourceBusy(item)), pendingBrowserSources.length + browserSources.size)
  const consistency = resolveConsistency(report, { protectedCount, attentionCount, waitingCount, settledPartial })
  return {
    totalCount: items.length, protectedCount, consistentCount, attentionCount, waitingCount, excludedCount,
    consistency, ...resolveLatestCheck(report),
  }
}
