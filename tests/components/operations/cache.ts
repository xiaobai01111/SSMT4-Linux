import { vi } from 'vitest'
import type { CacheBridge, CacheCleanupStatus, CacheItem, CachePolicy, CacheStatus, CacheSummary } from '@/features/storage/cache'

export const scanId = 'a-2-1', cleanId = 'a-2-2', rescanId = 'a-2-3'
// 扫描、清理和重扫分别由宿主签发编号；界面不应将它们互相替代。
export const scanned: CacheStatus = { operationId: scanId, phase: 'complete', processed: 3, issues: [], issueCount: 0 }
export const cleaned: CacheCleanupStatus = { operationId: cleanId, phase: 'complete', processed: 1, total: 1,
  deleted: 1, skipped: 0, failed: 0, issues: [], issueCount: 0, rescanId: null }
// 策略草稿和已生效策略一致，避免与状态通知场景混入重启提醒。
const policy: CachePolicy = { enabled: false, limitGiB: 8, retentionDays: 7, onStartup: false }

// 项目编号关联扫描快照，任务号关联宿主作业，两者不能互换。
export const cacheRow: CacheItem = {
  id: '0', count: 1, source: 'download', taskId: '9223372036854775801', label: 'Download cache',
  name: 'released.part', gameDownloadBlock: false, groupId: 'download-1', groupFiles: 1, groupAllocated: '2048',
  state: 'Safe', selectable: true, reason: 'verified unused', allocated: '2048', estimated: '2048',
  shared: false, directory: false, orphaned: false,
}
// 字节输入沿用协议中的十进制文本，展示端负责单位换算。
export const cacheSummary: CacheSummary = {
  items: 1, displayRows: 1, files: 1, safeItems: 1, retainedItems: 0, allocated: '2048', estimated: '2048',
  safe: '2048', retained: '0', inUse: '0', recoveryRequired: '0', unknown: '0', shared: '0',
  capacity: { limit: '8192', over: '0', protected: '0', reasons: [] }, sources: [{ source: 'download', files: 1, allocated: '2048' }],
}

export function cacheHost() {
  // 缺省为未启用后台清理，避免人工操作场景依赖另一条轮询通道。
  return {
    scan: vi.fn<CacheBridge['scan']>().mockResolvedValue({ value: { operationId: scanId } }),
    status: vi.fn<CacheBridge['status']>().mockResolvedValue({ value: scanned }),
    summary: vi.fn<CacheBridge['summary']>().mockResolvedValue({ value: cacheSummary }),
    page: vi.fn<CacheBridge['page']>().mockResolvedValue({ value: { items: [cacheRow], next: null } }),
    members: vi.fn<CacheBridge['members']>(),
    policy: vi.fn<CacheBridge['policy']>().mockResolvedValue({ value: { active: policy, activeIssue: null, saved: policy } }),
    autoStatus: vi.fn<CacheBridge['autoStatus']>().mockResolvedValue({ value: { enabled: false, phase: 'idle', operationId: null,
      scanId: null, cleanId: null, triggers: [], issue: null } }),
    cleanSafe: vi.fn<CacheBridge['cleanSafe']>().mockResolvedValue({ value: { operationId: cleanId } }),
    cleanStatus: vi.fn<CacheBridge['cleanStatus']>().mockResolvedValue({ value: cleaned }),
    cleanPage: vi.fn<CacheBridge['cleanPage']>(),
  }
}
