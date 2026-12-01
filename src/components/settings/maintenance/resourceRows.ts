import type { ResourceCheck } from '@/desktop/bridge'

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
  finished: Map<string, string | null>) {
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
const tones: Partial<Record<RowStatus, string>> = {
  synced: 'badge-success', pending: 'badge-warning', remoteNewer: 'badge-warning', notRegistered: 'badge-warning',
  syncing: 'badge-info', failed: 'badge-error',
}

export function statusTone(status: RowStatus) {
  return tones[status] ?? 'badge-ghost'
}

// 概览只统计已同步与待处理两类；未检测时待处理数量无意义，交由调用方显示占位。
export function rowSummary(rows: { status: RowStatus }[]) {
  const synced = rows.filter(row => row.status === 'synced').length
  const pending = rows.filter(row => statusTone(row.status) === 'badge-warning').length
  return { total: rows.length, synced, pending }
}
