import type { ResourceCheck } from '@/desktop/bridge'

type ResourceRow = { name: string, local: string | undefined, remote: string | undefined, status: RowStatus }

function manifestVersionKey(version: string) {
  const parts = version.split('.')
  // 三段点分版本排在旧整数之后；u64 的每个分量补齐 20 位后可精确排序。
  return `${parts.length}:${parts.map(part => part.padStart(20, '0')).join('.')}`
}

function manifestStatus(local?: string, remote?: string) {
  if (remote === undefined) return 'notIndexed'
  if (local === undefined) return 'notRegistered'
  if (local === remote) return 'synced'
  return manifestVersionKey(local) > manifestVersionKey(remote) ? 'localNewer' : 'remoteNewer'
}

export function resourceRows(report: ResourceCheck | undefined, preview: ResourceCheck['preview'],
  finished: Map<string, string | null>): ResourceRow[] {
  const local = new Map(Object.entries(report?.local ?? {}))
  const remote = new Map(Object.entries(preview?.remote ?? {}))
  const games = new Map(Object.entries(preview?.games ?? {}).map(([name, changed]) => [`Game/${name}`, changed]))
  // 游戏的仓库版本来自该提交的配置，是否待同步则取决于整包摘要。
  for (const [name, version] of Object.entries(report?.localGames ?? {})) local.set(`Game/${name}`, version)
  for (const [name, version] of finished) {
    // 游戏完成事件不带版本；只有待同步的包才用已交付的候选版。
    const delivered = version ?? (games.get(name) && remote.get(name))
    if (typeof delivered === 'string') local.set(name, delivered)
  }
  const names = new Set([...local.keys(), ...remote.keys(), ...games.keys()])
  // 总索引先行，其余本地与仓库条目共用一份稳定顺序。
  const first = names.delete('resource') ? ['resource'] : []
  return first.concat([...names].sort()).map(name => {
    const installed = local.get(name)
    const target = remote.get(name)
    if (games.has(name)) {
      const status: RowStatus = games.get(name) && !finished.has(name) ? 'pending' : 'synced'
      return { name, local: installed, remote: target, status }
    }
    const status: RowStatus = preview ? manifestStatus(installed, target) : 'notChecked'
    return { name, local: installed, remote: target, status }
  })
}

// 徽章配色只表达处理优先级，文案仍以 resourceRows 给出的状态为准。
export const statusKey = {
  synced: 'resource.status.synced', pending: 'resource.status.pending',
  remoteNewer: 'resource.status.remoteNewer', notRegistered: 'resource.status.notRegistered',
  localNewer: 'resource.status.localNewer', notIndexed: 'resource.status.notIndexed',
  notChecked: 'resource.status.notChecked', syncing: 'resource.status.syncing', failed: 'resource.status.failed',
} as const
type RowStatus = keyof typeof statusKey
type Count = 'synced' | 'pending' | 'failed'
const pending = { tone: 'badge-warning', count: 'pending' } as const
// 状态决定统计归属，不从徽章颜色反推；未检测、本地较新等中性状态不计入待同步。
const display: Partial<Record<RowStatus, { tone: string, count?: Count }>> = {
  synced: { tone: 'badge-success', count: 'synced' }, pending, remoteNewer: pending, notRegistered: pending,
  syncing: { tone: 'badge-info' }, failed: { tone: 'badge-error', count: 'failed' },
}

export function statusTone(status: RowStatus) {
  return display[status]?.tone ?? 'badge-ghost'
}

function summarizeGroup(title: string, rows: ResourceRow[] = []) {
  const counts = { synced: 0, pending: 0, failed: 0 }
  // 组头和页面摘要按同一份逐项状态计数，不按版本号重新推断游戏是否已同步。
  for (const { status } of rows) {
    const counter = display[status]?.count
    if (counter) counts[counter]++
  }
  return { title, rows, ...counts }
}

export function rowSummary(rows: ResourceRow[]) {
  // 用完整的包键归组，游戏与普通清单即使显示名相同也不会混用进度。
  const parts = Object.groupBy(rows, ({ name }) => {
    if (name === 'resource') return 'index'
    return name.startsWith('Game/') ? 'games' : 'manifests'
  })
  const index = summarizeGroup('resource.index', parts.index)
  const games = summarizeGroup('resource.group.games', parts.games)
  const manifests = summarizeGroup('resource.group.manifests', parts.manifests)
  // 总索引参与总计但单独展示，没有本地或仓库记录时不造占位行。
  return { total: rows.length, index: index.rows[0], groups: [games, manifests].filter(group => group.rows.length),
    synced: index.synced + games.synced + manifests.synced, pending: index.pending + games.pending + manifests.pending }
}
