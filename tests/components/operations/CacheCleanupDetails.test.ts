import { expect, test, vi } from 'vitest'
import CacheCleanupDetails from '@/components/settings/maintenance/cache/CacheCleanupDetails.vue'
import type { CacheCleanupItem, CacheCleanupPage, CacheCleanupStatus } from '@/features/storage/cache'
import type { ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { cacheHost, cleanId, cleaned } from './cache'
import { button, notice, readText } from './dom'

// 宿主可能提供业务原因码，也可能只有底层错误，因此两种都固定在夹具中。
const deleted: CacheCleanupItem = { id: '0', source: 'download', taskId: '9223372036854775801', outcome: 'deleted',
  code: 'CACHE_DELETED', reason: 'native success' }
const skipped: CacheCleanupItem = { ...deleted, id: '1', outcome: 'skipped', code: 'CACHE_KEPT',
  reason: 'still linked', reasonCode: 'cache.reason.multiplePaths' }
const failed: CacheCleanupItem = { ...deleted, id: '2', outcome: 'failed', code: 'CACHE_UNLINK_FAILED', reason: 'device is busy' }
// 翻页按协议使用 50 条为一页，尾页实际只剩最后一项。
const firstPage: CacheCleanupPage = { operationId: cleanId, next: 50, items: [deleted, skipped, failed,
  ...Array.from({ length: 47 }, (_, i) => ({ ...deleted, id: `${i + 3}` }))] }
const lastPage: CacheCleanupPage = { operationId: cleanId, next: null, items: [{ ...deleted, id: '50', taskId: null }] }
const report: CacheCleanupStatus = { ...cleaned, processed: 51, total: 51, deleted: 49, skipped: 1, failed: 1,
  issues: ['device is busy'], issueDetails: [failed], issueCount: 2 }

test('逐项结果按清理号懒加载，翻页失败时保留可读条目及已知诊断', async () => {
  const cache = cacheHost()
  const first = Promise.withResolvers<ProtonReply<CacheCleanupPage>>()
  cache.cleanPage.mockReturnValueOnce(first.promise)
    .mockResolvedValueOnce({ error: 'slot lookup failed', operationId: 'a-4-b' })
    .mockResolvedValueOnce({ value: lastPage }).mockResolvedValue({ value: firstPage })
  const { root } = await mountSurface(CacheCleanupDetails, { props: { status: report }, globals: { ssmt4Desktop: { cache } } })
  const details = root.querySelector('details')!
  // 明细默认折叠，首次展开前不能查询任何逐项数据。
  expect(cache.cleanPage).not.toHaveBeenCalled()
  details.querySelector('summary')!.click()
  expect(details.open).toBe(true)
  await vi.waitFor(() => expect(details.querySelector('[role="status"]')?.textContent).toBe('正在读取…'))
  expect(cache.cleanPage).toHaveBeenCalledExactlyOnceWith(cleanId, 0)
  first.resolve({ value: firstPage })
  await vi.waitFor(() => expect(details.querySelector('tbody tr')).not.toBeNull())

  // 同页涵盖删除、跳过和失败；项目标签与原始错误代码都能用于排查。
  expect(readText(details, 'td .badge').slice(0, 3)).toEqual(['已删除', '已跳过', '失败'])
  expect(details.querySelector('tbody')?.textContent).toContain('同一物理文件存在多个路径引用')
  expect(details.querySelector('tbody')?.textContent).toContain('CACHE_UNLINK_FAILED')
  expect(details.querySelector('tbody')?.textContent).toContain(deleted.taskId)
  expect(details.querySelector('nav')?.textContent).toContain('第 1 / 2 页')
  expect(button(details, '上一页').disabled).toBe(true)

  button(details, '下一页').click()
  // 逐项查询失败时仍展示已知问题摘要和当前可读的旧页。
  const error = '无法读取逐项清理结果。 [诊断 a-4-b]'
  await vi.waitFor(() => expect(notice(error)).toBeDefined())
  expect(notice(error)?.textContent).toContain('条目 2：device is busy')
  expect(notice(error)?.textContent).toContain('此处显示部分清理问题。')
  expect(details.querySelector('tbody th')?.textContent).toBe('0')
  // 重试以请求页游标为准，而不是以仍呈现的上一页游标为准。
  button(notice(error)!, '重试').click()
  await vi.waitFor(() => expect(details.querySelector('tbody th')?.textContent).toBe('50'))
  expect(details.querySelector('nav')?.textContent).toContain('第 2 / 2 页')
  expect(button(details, '下一页').disabled).toBe(true)
  // 返回首页时沿用同一清理号，不向扫描端申请新的快照。
  button(details, '上一页').click()
  await vi.waitFor(() => expect(details.querySelector('tbody th')?.textContent).toBe('0'))
  expect(cache.cleanPage.mock.calls).toEqual([[cleanId, 0], [cleanId, 50], [cleanId, 50], [cleanId, 0]])
})

test('宿主返回空明细时以通知说明，不展示空表或可点击的分页', async () => {
  const cache = cacheHost()
  cache.cleanPage.mockResolvedValue({ value: { operationId: cleanId, items: [], next: null } })
  const { root } = await mountSurface(CacheCleanupDetails, { props: { status: cleaned }, globals: { ssmt4Desktop: { cache } } })
  root.querySelector('summary')!.click()
  // 已处理计数和明细快照可能不同步，不填充客户端猜测的记录。
  await vi.waitFor(() => expect(notice('此页没有逐项清理结果。')).toBeDefined())
  expect(root.querySelector('table, nav')).toBeNull()
  expect(cache.cleanPage).toHaveBeenCalledExactlyOnceWith(cleanId, 0)
})
