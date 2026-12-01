import { expect, test, vi } from 'vitest'
import CacheManagementSettings from '@/components/settings/maintenance/cache/CacheManagementSettings.vue'
import type { CacheCleanupStatus, CacheStatus } from '@/features/storage/cache'
import type { ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { cacheHost, cacheRow, cacheSummary, cleanId, cleaned, rescanId, scanId, scanned } from './cache'
import { button, notice, readText } from './dom'

test('人工清理续查执行号而不重复删除，随后跟随宿主指定的重扫', async () => {
  const cache = cacheHost()
  // 启动清理与重扫快照分开等待，不能让两个宿主阶段在一帧内完成。
  const begin = Promise.withResolvers<ProtonReply<{ operationId: string }>>()
  const sweep = Promise.withResolvers<ProtonReply<CacheStatus>>()
  cache.cleanSafe.mockReturnValue(begin.promise)
  cache.cleanStatus.mockResolvedValueOnce({ value: { ...cleaned, phase: 'cleaning', total: 5, processed: 2, deleted: 2 } })
    .mockResolvedValueOnce({ error: 'cleanup status temporarily offline', operationId: cleanId })
    .mockResolvedValueOnce({ value: { ...cleaned, total: 5, processed: 5, deleted: 3, skipped: 1, failed: 1, rescanId } })
  // 重扫阶段由不同编号报告，直到确认完成才更新占用结果。
  cache.status.mockResolvedValueOnce({ value: scanned })
    .mockResolvedValueOnce({ value: { ...scanned, operationId: rescanId, phase: 'scanning', processed: 2 } })
    .mockReturnValueOnce(sweep.promise)
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  button(root, '扫描').click()
  await vi.waitFor(() => expect(button(root, '安全清理').disabled).toBe(false))
  button(root, '安全清理').click()
  const progress = await vi.waitFor(() => {
    const element = root.querySelector<HTMLProgressElement>('progress[aria-label="清理进度"]')
    expect(element).not.toBeNull()
    return element!
  })
  // 启动请求尚无宿主总数；进度应不定，而不是显示为零完成。
  expect(progress.hasAttribute('value')).toBe(false)
  expect(cache.cleanStatus).not.toHaveBeenCalled()
  begin.resolve({ value: { operationId: cleanId } })
  await vi.waitFor(() => expect(progress.value).toBe(2))
  expect(progress.max).toBe(5)
  expect(root.querySelector('.cleanup-summary')?.textContent).toContain('已处理 2 / 5 项')

  // 查询断线不等于任务未执行；只能续读已经签发的清理编号。
  const failure = '无法读取清理进度，可继续查询本次清理。 [诊断 a-2-2]'
  await vi.waitFor(() => expect(notice(failure)).toBeDefined())
  expect(root.querySelector('progress[aria-label="清理进度"]')).toBeNull()
  expect(button(root, '安全清理').disabled).toBe(true)
  button(notice(failure)!, '继续读取清理进度').click()
  await vi.waitFor(() => expect(root.querySelector('.results')?.textContent).toContain('正在重新扫描…'))
  // 已结束的清理各项计数仍有意义，展示不应随正在重扫而清零。
  expect(readText(root, '.cleanup-summary li')).toEqual(['已删除 3 项', '已跳过 1 项', '失败 1 项'])
  expect(notice('清理完成，部分项目处理失败。 [诊断 a-2-2]')).toBeDefined()
  expect(cache.cleanSafe).toHaveBeenCalledExactlyOnceWith(scanId)
  expect(cache.cleanStatus.mock.calls).toEqual([[cleanId], [cleanId], [cleanId]])

  // 重扫更新占用列表，不销毁之前的执行结果；重扫编号来自终态回执。
  cache.summary.mockResolvedValue({ value: { ...cacheSummary, safeItems: 0 } })
  cache.page.mockResolvedValue({ value: { items: [{ ...cacheRow, name: 'retained.part', state: 'Retained' }], next: null } })
  sweep.resolve({ value: { ...scanned, operationId: rescanId } })
  await vi.waitFor(() => expect(root.querySelector('.results-table')?.textContent).toContain('retained.part'))
  expect(cache.page).toHaveBeenLastCalledWith(rescanId, 0)
  expect(root.querySelector('.cleanup-details summary')?.textContent).toBe('逐项清理结果')
  expect(cache.scan).toHaveBeenCalledExactlyOnceWith()
})

test('自动清理有独立进度和触发来源，失败重试不会提交新的清理', async () => {
  const cache = cacheHost()
  // 自动清理由宿主触发，前端只订阅读取状态的两个入口。
  const report = Promise.withResolvers<ProtonReply<CacheCleanupStatus>>()
  cache.autoStatus.mockResolvedValueOnce({ error: 'automatic status offline', operationId: 'b-2-c' })
    .mockResolvedValue({ value: { enabled: true, phase: 'cleaning', operationId: 'b-2-1', scanId: null,
      cleanId, triggers: ['startup', 'download'], issue: null } })
  cache.cleanStatus.mockReturnValue(report.promise)
  const { root } = await mountSurface(CacheManagementSettings, { globals: { ssmt4Desktop: { cache } } })
  const failure = '无法读取后台缓存状态。 [诊断 b-2-c]'
  await vi.waitFor(() => expect(notice(failure)).toBeDefined())
  expect(root.querySelector('.capacity')).toBeNull()
  button(notice(failure)!, '重试').click()
  const status = await vi.waitFor(() => {
    const section = root.querySelector('section[aria-label="后台清理进度"]')
    expect(section).not.toBeNull()
    return section!
  })
  // 自动状态先到可以显示触发来源和不定进度，不能提前宣称已有容量结果。
  expect(root.querySelector('.automatic')?.textContent).toContain('触发来源（应用启动 · 下载缓存）')
  expect(root.querySelector('.automatic')?.textContent).toContain('正在后台清理缓存…')
  expect(root.querySelector('.capacity dl')).toBeNull()
  expect(status.querySelector('progress')?.hasAttribute('value')).toBe(false)

  // 后台进度从对应清理号读取，不混入人工扫描，也不据此估计缓存占用。
  report.resolve({ value: { ...cleaned, phase: 'cleaning', total: 4, processed: 1 } })
  await vi.waitFor(() => expect(status.querySelector('progress')?.value).toBe(1))
  expect(status.querySelector('progress')?.max).toBe(4)
  expect(cache.cleanStatus).toHaveBeenCalledExactlyOnceWith(cleanId)
  expect(root.querySelector('section[aria-label="清理进度"]')).toBeNull()
  expect(cache.scan).not.toHaveBeenCalled()
  expect(cache.cleanSafe).not.toHaveBeenCalled()
})
