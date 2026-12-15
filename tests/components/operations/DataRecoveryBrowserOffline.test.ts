import { expect, test, vi } from 'vitest'
import type { MetadataBridge } from '@/desktop/metadata'
import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import { mountRecovery, recoveryHost, row } from './recoveryFixtures'

// 救援窗口按离线原因合并同一入口，不按角色或来源分别启动核对。
const records = ['browser-bookmarks', 'browser-mod-preferences'].flatMap(kind => ['a', 'b'].map(origin => ({
  kind, id: `${kind}-${origin}`, key: origin.repeat(64), generation: 1, fields: [], actions: [],
  state: 'unavailable', browserOffline: true, reason: 'dataRecovery.reason.browserOfflineRequired',
} satisfies MetadataItem)))
const status: MetadataStatus = { reportId: 'before', mode: 'recovery', directory: '/fixture/Metadata', startedAt: 0, closedAt: null,
  interrupted: false, pending: false, items: records }
const action = (root: ParentNode) => root.querySelector<HTMLButtonElement>('.exception-panel .issue-browser-offline')!
const receipt = (root: ParentNode) => root.querySelector<HTMLElement>('#metadata-browser-offline-result')

test('独占核对合并四条记录；差异回到可处理行，未返回的旧项不能算已恢复', async () => {
  const bridge = recoveryHost(status)
  // 四条旧证据里有一条没返回；它和不可读的记录都不能算一致。
  const fresh: MetadataStatus = { ...status, reportId: 'offline', items: [
    { ...records[0]!, browserOffline: undefined, state: 'consistent', reason: null },
    { ...records[1]!, browserOffline: undefined, state: 'missing', actions: ['restore'], reason: null },
    { ...records[2]!, browserOffline: undefined, state: 'unavailable', reason: '原目录不可读' },
  ] }
  const checkBrowserOffline = vi.fn<MetadataBridge['checkBrowserOffline']>().mockResolvedValueOnce({ value: { outcome: 'partial', report: fresh } })
    .mockResolvedValueOnce({ value: { outcome: 'checked', report: { ...fresh, items: records.map(item => ({ ...item, browserOffline: undefined, reason: null, state: 'consistent' })) } } })
  const { root } = await mountRecovery({ ...bridge, checkBrowserOffline })
  // 所有记录共享一个按钮，避免启动多个竞争原档案的读取者。
  await vi.waitFor(() => expect(action(root)?.disabled).toBe(false))
  expect(root.querySelectorAll('.exception-panel .issue-item')).toHaveLength(1)
  expect(action(root).closest('li')?.textContent).toContain('4 项浏览器数据需要离线核对')
  action(root).click()
  await vi.waitFor(() => expect(receipt(root)?.dataset.outcome).toBe('partial'))
  expect(receipt(root)?.textContent).toMatch(/1 项一致，1 项有差异可处理，2 项仍待确认/)
  // 已确认的缺失可以交给用户决策，未读记录仍只显示原因。
  expect(row(root, records[1]!.kind, { key: records[1]!.key }).querySelector('input[value=restore]')).not.toBeNull()
  expect(root.querySelector('.exception-panel')?.textContent).toContain('原目录不可读')
  action(root).click()
  await vi.waitFor(() => expect(receipt(root)?.dataset.outcome).toBe('checked'))
  expect(receipt(root)?.textContent).toMatch(/4 项一致，0 项有差异可处理，0 项仍待确认/)
  expect(action(root)).toBeNull()
  expect(bridge.plan).not.toHaveBeenCalled()
  expect(bridge.restart).not.toHaveBeenCalled()
})

test.each(['busy', 'unavailable'] as const)('核对受阻（%s）不丢弃原记录，不启动或取消排队中的恢复', async outcome => {
  // 排队中的回执不属于本次核对，不应被合并或清理。
  // 忙碌及不可用都没有新报告，原异常和待办必须继续可见。
  const receiptItem: MetadataItem = { ...records[0]!, browserOffline: undefined, id: 'receipt', key: 'c'.repeat(64), receiptState: 'awaitingCheck' }
  const bridge = recoveryHost({ ...status, pending: true, items: [...records, receiptItem] })
  const checkBrowserOffline = vi.fn<MetadataBridge['checkBrowserOffline']>().mockResolvedValue({ value: { outcome } })
  const { root } = await mountRecovery({ ...bridge, checkBrowserOffline })
  await vi.waitFor(() => expect(action(root)?.disabled).toBe(false))
  action(root).click()
  await vi.waitFor(() => expect(receipt(root)?.dataset.outcome).toBe(outcome))
  expect(root.querySelectorAll('.exception-panel .issue-item')).toHaveLength(2)
  expect(receipt(root)?.textContent).not.toContain('项一致')
  expect(root.querySelector('#metadata-receipt-awaiting-check')).not.toBeNull()
  expect(bridge.restart).not.toHaveBeenCalled()
  expect(bridge.cancel).not.toHaveBeenCalled()
  expect(bridge.check).not.toHaveBeenCalled()
})
