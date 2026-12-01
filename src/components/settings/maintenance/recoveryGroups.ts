import type { MetadataItem } from '@/desktop/bridge'

export type RecoveryGroupId = 'core' | 'config' | 'games' | 'components' | 'browser' | 'other'
export type RecoveryIcon = 'shield' | 'settings' | 'grid' | 'cpu' | 'link' | 'box'

export interface RecoveryKindCluster {
  kind: string
  items: MetadataItem[]
  attentionCount: number
}

export interface RecoveryGroup {
  id: RecoveryGroupId
  titleKey: string
  icon: RecoveryIcon
  items: MetadataItem[]
  clusters: RecoveryKindCluster[]
  attentionCount: number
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

// 仅“一致”视为无需关注，其余差异、缺失、不可用或挂起项均默认展开。
export function itemNeedsAttention(item: MetadataItem) {
  return item.state !== 'consistent'
}

// 未登记的新类别归入“其他项目”，保证新协议字段不会在界面丢失。
export function resolveGroupId(kind: string): RecoveryGroupId {
  const normalized = normalizeRecoveryKind(kind)
  if (!Object.hasOwn(kindToGroup, normalized)) return 'other'
  return kindToGroup[normalized] ?? 'other'
}

function clusterByKind(items: MetadataItem[]): RecoveryKindCluster[] {
  const buckets: RecoveryKindCluster[] = []
  for (const item of items) {
    let cluster = buckets.find(entry => entry.kind === item.kind)
    if (!cluster) {
      cluster = { kind: item.kind, items: [], attentionCount: 0 }
      buckets.push(cluster)
    }
    cluster.items.push(item)
    if (itemNeedsAttention(item)) cluster.attentionCount += 1
  }
  // 类内将含异常的子类型排在前面，全一致的子类型收拢在后方便于折叠查看。
  return buckets.sort((left, right) => Number(right.attentionCount > 0) - Number(left.attentionCount > 0))
}

// 仅返回包含实际条目的分组，避免空大类占满异常页视野。
export function buildRecoveryGroups(items: MetadataItem[]): RecoveryGroup[] {
  const partitioned: Record<RecoveryGroupId, MetadataItem[]> = {
    core: [], config: [], games: [], components: [], browser: [], other: [],
  }
  for (const item of items) {
    partitioned[resolveGroupId(item.kind)].push(item)
  }
  const groups: RecoveryGroup[] = []
  for (const spec of groupSpecs) {
    const groupItems = partitioned[spec.id]
    if (!groupItems.length) continue
    const clusters = clusterByKind(groupItems)
    const attentionCount = groupItems.filter(itemNeedsAttention).length
    groups.push({ ...spec, items: groupItems, clusters, attentionCount })
  }
  return groups
}

// 混合分组只展开含异常的子类型；整组全一致时预设子类打开，方便外层一次点击直接查看条目。
export function buildDefaultExpansion(groups: RecoveryGroup[]) {
  const expandedGroups: Record<string, boolean> = {}
  const expandedClusters: Record<string, boolean> = {}
  for (const group of groups) {
    const hasAttention = group.attentionCount > 0
    expandedGroups[group.id] = hasAttention
    for (const cluster of group.clusters) {
      expandedClusters[cluster.kind] = hasAttention ? cluster.attentionCount > 0 : true
    }
  }
  return { groups: expandedGroups, clusters: expandedClusters }
}
