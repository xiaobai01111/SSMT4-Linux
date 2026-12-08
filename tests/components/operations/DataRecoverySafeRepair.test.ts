import { expect, test, vi } from 'vitest'
import type { MetadataStatus } from '@/desktop/bridge'
import type { MetadataBridge, MetadataSafeRepairResult } from '@/desktop/metadata'
import { control, mountRecovery, recoveryHost, row } from './recoveryFixtures'

const report: MetadataStatus = {
  reportId: 'before', directory: '/test/Metadata', startedAt: null, closedAt: null, interrupted: null,
  mode: 'normal', pending: false, items: [],
}
// 修复回执给出新的派生报告，其中合法编辑和缺失项仍需用户决定。
const after: MetadataStatus = {
  ...report, mode: 'recovery', reportId: 'after', items: [
    { id: 'changed', kind: 'config-home-games', key: 'global', state: 'changed', fields: ['selected'], generation: 2, actions: ['restore', 'accept'] },
    { id: 'missing', kind: 'config-game', key: 'game', state: 'missing', fields: [], generation: 1, actions: ['restore'] },
  ],
}

// 先从按钮进入真实确认框；只挂载页面不能触发修复。
async function openRepair(root: ParentNode) {
  await vi.waitFor(() => expect(control(root, 'safe-repair').disabled).toBe(false))
  control(root, 'safe-repair').click()
  await vi.waitFor(() => expect(root.querySelector('#metadata-confirmation[open]')?.textContent).toContain('不会修改或删除文件'))
}

const receipt = (root: ParentNode) => root.querySelector('#metadata-safe-repair-result')?.textContent

test('确认后只修复派生回执，合法编辑与缺失仍显示待处理', async () => {
  const bridge = recoveryHost(report)
  const success: MetadataSafeRepairResult = { outcome: 'repaired', report: after, reportRebuilt: true, headResults: 3, unverifiedHeadResults: 1 }
  const safeRepair = vi.fn<MetadataBridge['safeRepair']>().mockResolvedValueOnce({ value: success })
    .mockResolvedValueOnce({ value: { outcome: 'noChange', report: after, reportRebuilt: false, headResults: 0, unverifiedHeadResults: 1 } })
  const { root } = await mountRecovery({ ...bridge, safeRepair })
  await openRepair(root)
  // 确认前返回不得写入，后面的提交须从一个新的对话框开始。
  control(root, 'confirm-back').click()
  expect(safeRepair).not.toHaveBeenCalled()
  await openRepair(root)
  root.querySelector('dialog form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  await vi.waitFor(() => expect(receipt(root)).toContain('已重新生成保存的校验报告'))
  expect(receipt(root)).toContain('无法核实，未改动其校验结果的项目：1 项')
  expect(row(root, 'config-home-games').querySelector('.state-badge')?.textContent).toContain('与可信副本不同')
  expect(row(root, 'config-game').querySelector('.state-badge')?.textContent).toContain('缺失')
  // 安全修复不能授权还原，也不能把本轮结果冒充新一轮检查。
  expect(control(root, 'plan').disabled).toBe(true)
  expect(bridge.plan).not.toHaveBeenCalled()
  expect(bridge.check).not.toHaveBeenCalled()
  // 再次运行没有可修内容，不能沿用上一轮的修复成功回执。
  await openRepair(root)
  root.querySelector('dialog form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  await vi.waitFor(() => expect(receipt(root)).toContain('能够核实的校验结果无需修改'))
  expect(receipt(root)).not.toContain('已重新生成保存的校验报告')
})

// 两类保护都拒绝写入，但各有可供用户判断的原因。
test.each([
  ['pending', '有尚未完成的恢复待办'],
  ['protected', '无法通过校验重新生成'],
] as const)('受保护结果 %s 保留已展示的状态，不声称已修复', async (outcome, text) => {
  const safeRepair = vi.fn<MetadataBridge['safeRepair']>().mockResolvedValue({ value: { outcome } })
  const { root } = await mountRecovery({ ...recoveryHost(after), safeRepair })
  await openRepair(root)
  root.querySelector('dialog form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  await vi.waitFor(() => expect(receipt(root)).toContain(text))
  expect(receipt(root)).not.toContain('已修复')
  expect(row(root, 'config-game').querySelector('.state-badge')?.textContent).toContain('缺失')
})
