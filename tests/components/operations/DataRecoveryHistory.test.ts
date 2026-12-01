import { expect, test, vi } from 'vitest'
import DataRecoverySettings from '@/components/settings/maintenance/DataRecoverySettings.vue'
import type { MetadataHistoryPage } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']

test('归档按游标分页，保留隐藏状态、任务号与终态，失败不丢当前页', async () => {
  const exactId = '9223372036854775806'
  // 宿主的任务号与游标都超过双精度安全范围，因此以原字符串比较。
  const cursor = '9223372036854775801'
  const first: MetadataHistoryPage = { rows: [{ kind: 'download-history', key: exactId, jobId: exactId,
    status: 'complete', hidden: true, updatedMs: 1712345000123, subjectKind: 'game', subjectId: 'demo', stageCount: 3,
    retryOf: '9223372036854775804', cursor }], nextCursor: cursor }
  const second: MetadataHistoryPage = { rows: [{ kind: 'maintenance-history', key: '1', runId: '1', jobId: exactId,
    status: 'interrupted', hidden: false, action: 'verify' }], nextCursor: null }
  const history = vi.fn<Bridge['history']>().mockResolvedValueOnce({ value: first }).mockResolvedValueOnce({ error: 'offline', operationId: 'a-2-b' })
    .mockResolvedValueOnce({ value: second }).mockResolvedValueOnce({ value: first })
  // 归档独立于当前报告的差异；空报告仍能查询历史。
  const status = vi.fn<Bridge['status']>().mockResolvedValue({ value: {
    reportId: 'archive-check', directory: '/home/example/.SSMT4-Linux/Metadata', startedAt: null, closedAt: null,
    interrupted: false, mode: 'normal', pending: false, items: [],
  } })
  const { root } = await mountSurface(DataRecoverySettings, { globals: { ssmt4Desktop: { metadata: { status, history } } } })
  const open = await vi.waitFor(() => button(root, '查看归档历史'))
  expect(history).not.toHaveBeenCalled()
  open.click()
  const archive = root.querySelector('#metadata-history')!
  await vi.waitFor(() => expect(archive.textContent).toContain(exactId))
  expect(archive.textContent).toContain('已在下载中心隐藏')
  expect(archive.textContent).toContain('已完成')
  expect(archive.textContent).toContain('已归档阶段：3')
  expect(archive.textContent).toContain('重试自任务 9223372036854775804')
  expect(archive.textContent).toContain(new Date(1712345000123).toLocaleString('zh-CN'))
  // 归档是只读视图：不出现重试、卸载或运行入口。
  expect([...archive.querySelectorAll('button')].map(element => element.textContent?.trim())).toEqual(['上一页', '下一页'])
  expect(button(archive, '上一页').disabled).toBe(true)
  button(archive, '下一页').click()
  await vi.waitFor(() => expect(notice('无法读取这页归档历史。 [诊断 a-2-b]')).toBeDefined())
  // 分页失败保留当前页内容及下一页游标，方便同一请求重试。
  expect(archive.textContent).toContain('已在下载中心隐藏')
  button(archive, '下一页').click()
  await vi.waitFor(() => expect(archive.textContent).toContain(`安装任务 ${exactId}`))
  expect(archive.textContent).toContain('已中断')
  expect(button(archive, '下一页').disabled).toBe(true)
  // 到末页后不能继续，返回首页必须移除请求参数。
  button(archive, '上一页').click()
  await vi.waitFor(() => expect(archive.textContent).toContain('已在下载中心隐藏'))
  expect(history.mock.calls).toEqual([[], [cursor], [cursor], []])
})
