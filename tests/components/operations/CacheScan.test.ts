import { expect, test, vi } from 'vitest'
import CacheManagementSettings from '@/components/settings/maintenance/cache/CacheManagementSettings.vue'
import type { CacheItem, CacheStatus, CacheSummary } from '@/features/storage/cache'
import type { ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { cacheHost, cacheRow, cacheSummary, scanned, scanId } from './cache'
import { button, notice, readText } from './dom'

// 两个显示行共享下载任务；合并的数据块仍是 51 个可逐项选择的成员。
const game: CacheItem = { ...cacheRow, id: '1', count: 51, name: 'blocks', label: 'Fixture game',
  groupFiles: 52, groupAllocated: '55296', allocated: '52224', gameDownloadBlock: true, orphaned: true,
  reasonCode: 'cache.reason.transferSettled' }
const protectedEntry: CacheItem = { ...game, id: '52', count: 1, name: 'open.lock', gameDownloadBlock: false,
  allocated: '3072', state: 'InUse', selectable: false, shared: true, orphaned: false, reasonCode: undefined, reason: 'native lock held' }
// 未知挂载点计入总量，但不能归入业务来源或变为可选候选。
const unknown: CacheItem = { ...cacheRow, id: '53', source: null, groupId: 'unknown-1', name: 'foreign.tmp',
  state: 'Unknown', taskId: null, selectable: false, reason: 'unclassified mount' }
const overview: CacheSummary = { ...cacheSummary, items: 53, files: 53, displayRows: 3, safeItems: 51,
  allocated: '57344', safe: '52224', inUse: '3072', unknown: '2048', estimated: '52224', shared: '3072',
  capacity: { limit: '20480', over: '36864', protected: '5120', reasons: ['InUse', 'Partial'] },
  sources: [{ source: 'download', files: 52, allocated: '55296' }] }
const members = Array.from({ length: 51 }, (_, index) => ({ id: `${index + 100}`, allocated: '1024' }))

test('扫描部分完成时显示确认占用、宿主分组和未知归属', async () => {
  const cache = cacheHost()
  const complete = Promise.withResolvers<ProtonReply<CacheStatus>>()
  cache.status.mockResolvedValueOnce({ value: { ...scanned, phase: 'scanning' } }).mockReturnValueOnce(complete.promise)
  cache.summary.mockResolvedValue({ value: overview })
  cache.page.mockResolvedValue({ value: { items: [game, protectedEntry, unknown], next: null } })
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  // 未盘点时没有可授权清理的条目，也不能展示上一轮进度。
  expect(root.querySelector('.results')?.textContent).toContain('尚未扫描')
  expect(button(root, '安全清理').disabled).toBe(true)
  button(root, '扫描').click()
  await vi.waitFor(() => expect(root.querySelector('.results')?.textContent).toContain('已检查 3 个任务目录'))
  expect(root.querySelector('.results-table')).toBeNull()
  expect(button(root, '正在扫描…').disabled).toBe(true)

  // 目录未完全扫完时，只标注已确认的超额，并持续保留未知归属与锁定文件的原因。
  complete.resolve({ value: { ...scanned, phase: 'partial', issues: ['mount inaccessible'], issueCount: 1 } })
  await vi.waitFor(() => expect(root.querySelector('.results-table')).not.toBeNull())
  expect(notice('mount inaccessible')).toBeDefined()
  expect(root.querySelector('.capacity')?.textContent).toContain('已确认超额')
  expect(readText(root, '.capacity dd')).toEqual(['20 KiB', '36 KiB', '5 KiB'])
  expect(readText(root, '.cache-summary .stat-value')).toEqual(['56 KiB', '51 KiB', '3 KiB', '2 KiB'])
  // 分类占比不把未分类的空间分摊给下载缓存。
  expect(root.querySelector('.category-button progress')?.getAttribute('value')).toBe('100')
  expect(readText(root, '.results-table .group bdi')).toEqual(['Fixture game', cacheRow.taskId, '未知归属'])
  // 同一任务下的共享块和孤立文件是独立提示，不能只看可清理徽标。
  const results = root.querySelector('.results-table')!
  expect(results.textContent).toContain('Fixture game游戏下载块.zst*51')
  expect(results.textContent).toContain('传输已结束，该对象无需用于恢复')
  expect(results.textContent).toContain('孤立文件')
  expect(results.textContent).toContain('合计 51 KiB')
  expect(results.textContent).toContain('共享块')
  expect(results.textContent).toContain('unclassified mount')
  expect(results.querySelector('input')).toBeNull()
})

test('展开合并项目只读取成员；跨页和收起仍保留实际勾选', async () => {
  const cache = cacheHost()
  cache.summary.mockResolvedValue({ value: overview })
  cache.page.mockResolvedValue({ value: { items: [game, protectedEntry, unknown], next: null } })
  cache.members.mockResolvedValueOnce({ value: { items: members.slice(0, 50), next: 50 } })
    .mockResolvedValueOnce({ value: { items: members.slice(50), next: null } })
    .mockResolvedValue({ value: { items: members.slice(0, 50), next: 50 } })
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  button(root, '扫描').click()
  await vi.waitFor(() => expect(root.querySelector('.results-table')).not.toBeNull())
  // 外层分页不附带成员清单；只有主动展开才读取成员页。
  expect(cache.members).not.toHaveBeenCalled()
  const table = root.querySelector('.results-table')!
  button(table, '展开明细').click()
  await vi.waitFor(() => expect(table.querySelector('[role="status"]')?.textContent).toBe('1–50 / 51'))
  expect(button(table, '上一页').disabled).toBe(true)
  expect(button(table, '收起明细').getAttribute('aria-expanded')).toBe('true')

  // 勾选的是原始成员号，不是合并后的显示行号；页游标不参与勾选身份。
  table.querySelector<HTMLInputElement>('#cache-member-100')!.click()
  button(table, '下一页').click()
  await vi.waitFor(() => expect(table.querySelector('[role="status"]')?.textContent).toBe('51–51 / 51'))
  expect(button(table, '下一页').disabled).toBe(true)
  table.querySelector<HTMLInputElement>('#cache-member-150')!.click()
  button(table, '上一页').click()
  await vi.waitFor(() => expect(table.querySelector<HTMLInputElement>('#cache-member-100')?.checked).toBe(true))
  expect(button(root, '清理所选（2）').disabled).toBe(false)
  expect(cache.members.mock.calls).toEqual([[scanId, { id: '1', offset: 0 }], [scanId, { id: '1', offset: 50 }],
    [scanId, { id: '1', offset: 0 }]])
  // 收起只隐藏这一组的明细，不清空跨页选择或额外读取宿主。
  button(table, '收起明细').click()
  await vi.waitFor(() => expect(table.querySelector('#cache-member-100')).toBeNull())
  expect(button(root, '清理所选（2）').disabled).toBe(false)
})
