import { expect, test, vi } from 'vitest'
import CacheManagementSettings from '@/components/settings/maintenance/cache/CacheManagementSettings.vue'
import type { CachePage, CacheSummary } from '@/features/storage/cache'
import type { ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { cacheHost, cacheRow, cacheSummary, scanId } from './cache'
import { button, notice } from './dom'

// 51 个项目跨两页共享同一宿主分组，每页都提供分组的总文件数。
const pageOne: CachePage = { items: Array.from({ length: 50 }, (_, index) => ({ ...cacheRow,
  id: `${index}`, name: `archive-${index}.part`, groupAllocated: '104448', groupFiles: 51 })), next: 50 }
const pageTwo: CachePage = { items: [{ ...cacheRow, id: '50', name: 'last-archive.part', groupAllocated: '104448', groupFiles: 51 }], next: null }
const byPage: CacheSummary = { ...cacheSummary, items: 51, displayRows: 51, files: 51, safeItems: 51,
  allocated: '104448', estimated: '104448', safe: '104448', sources: [{ source: 'download', files: 51, allocated: '104448' }] }

test('分页失败保留原页和勾选，重试只请求原游标', async () => {
  const cache = cacheHost()
  cache.summary.mockResolvedValue({ value: byPage })
  cache.page.mockResolvedValueOnce({ value: pageOne }).mockResolvedValueOnce({ error: 'cannot read cache page', operationId: 'a-3-1' })
    .mockResolvedValueOnce({ value: pageTwo }).mockResolvedValue({ value: pageOne })
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  button(root, '扫描').click()
  // 等分页控件出现，确保测试的点击来自已经提交到页面的宿主快照。
  const pagination = await vi.waitFor(() => {
    const nav = root.querySelector('nav[aria-label="缓存分页"]')
    expect(nav).not.toBeNull()
    return nav!
  })
  expect(pagination.textContent).toContain('第 1 / 2 页')
  // 勾选先于分页，后面用同一条目检查回到首页后的持久选择。
  root.querySelector<HTMLInputElement>('input[aria-label="选择 archive-0.part"]')!.click()
  button(pagination, '下一页').click()

  // 请求失败时仍可读前一页；通知中的重试不应改为重新扫描。
  const error = '无法读取此页缓存结果，请重试。 [诊断 a-3-1]'
  await vi.waitFor(() => expect(notice(error)).toBeDefined())
  expect(pagination.textContent).toContain('第 1 / 2 页')
  expect(button(root, '清理所选（1）').disabled).toBe(false)
  button(notice(error)!, '重试').click()
  await vi.waitFor(() => expect(pagination.textContent).toContain('第 2 / 2 页'))
  expect(root.querySelector('.results-table')?.textContent).toContain('last-archive.part')
  expect(button(pagination, '下一页').disabled).toBe(true)
  // 已到尾页只能返回，下一页按钮不能发送空游标。
  button(pagination, '上一页').click()
  await vi.waitFor(() => expect(root.querySelector<HTMLInputElement>('input[aria-label="选择 archive-0.part"]')?.checked).toBe(true))
  expect(cache.page.mock.calls).toEqual([[scanId, 0], [scanId, 50], [scanId, 50], [scanId, 0]])
  expect(cache.scan).toHaveBeenCalledExactlyOnceWith()
})

test('切换缓存分类等待摘要和结果一起提交，并将清理限定于当前范围', async () => {
  const cache = cacheHost()
  const logPage = Promise.withResolvers<ProtonReply<CachePage>>()
  // 不含日志的总范围和日志范围分别提供摘要与页，换范围不是重扫。
  const logs = { ...cacheRow, source: 'logs', label: 'Closed logs', name: 'window.log' } as const
  cache.page.mockResolvedValueOnce({ value: { items: [cacheRow], next: null } }).mockReturnValueOnce(logPage.promise)
  cache.summary.mockResolvedValueOnce({ value: cacheSummary })
    .mockResolvedValue({ value: { ...cacheSummary, sources: [{ source: 'logs', files: 1, allocated: '2048' }] } })
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  button(root, '扫描').click()
  await vi.waitFor(() => expect(root.querySelector('.results-table')).not.toBeNull())
  const tables = () => root.querySelector('.results-table')
  // 故意复用行号，确认切换范围不会误认另一个项目为已选。
  root.querySelector<HTMLInputElement>('input[aria-label="选择 released.part"]')!.click()
  const categories = root.querySelector('.cache-categories')!
  const all = button(categories, '全部缓存（不含日志）')
  const logsButton = [...categories.querySelectorAll('button')].find(entry => entry.textContent?.includes('应用日志'))!
  logsButton.click()
  await vi.waitFor(() => expect(tables()?.getAttribute('aria-busy')).toBe('true'))
  expect(all.getAttribute('aria-pressed')).toBe('true')
  expect(button(root, '安全清理').disabled).toBe(true)

  // 摘要先到不能抢切分类；内页与清理请求只有在新范围完整后才能使用该范围。
  logPage.resolve({ value: { items: [logs], next: null } })
  await vi.waitFor(() => expect(tables()?.textContent).toContain('window.log'))
  expect(root.querySelector('#cache-results-title')?.textContent).toContain('应用日志')
  expect(logsButton.getAttribute('aria-pressed')).toBe('true')
  expect(root.querySelector<HTMLInputElement>('input[aria-label="选择 window.log"]')?.checked).toBe(false)
  // 同一批快照支持多个来源，摘要和页请求都必须带当前来源。
  expect(cache.summary).toHaveBeenLastCalledWith(scanId, 'logs')
  expect(cache.page).toHaveBeenLastCalledWith(scanId, 0, 'logs')
  // 除分页之外，安全清理的 IPC 也必须收到相同的范围参数。
  button(root, '安全清理').click()
  await vi.waitFor(() => expect(notice('清理完成')).toBeDefined())
  expect(cache.cleanSafe).toHaveBeenCalledExactlyOnceWith(scanId, 'logs')
})

test('网页缓存管理不显示操作，提示打开桌面应用', async () => {
  const { root } = await mountSurface(CacheManagementSettings)
  // 网页没有原生盘点，隐藏依赖宿主的清理入口。
  expect(root.querySelector('.cache-actions')).toBeNull()
  expect(notice('请在桌面应用中使用缓存管理。')).toBeDefined()
})
