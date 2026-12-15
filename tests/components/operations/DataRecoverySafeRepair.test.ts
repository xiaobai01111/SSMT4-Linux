import { expect, test, vi } from 'vitest'
import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import type { MetadataBridge, MetadataSafeRepairResult } from '@/desktop/metadata'
import { notice } from './dom'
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

test('确认修复报告后逐个只读核对来源；一致项退出等待，差异和重试仍由用户决定', async () => {
  // 书签与偏好共用来源，另一来源的草稿必须单独读取。
  const first = 'a'.repeat(64), second = 'b'.repeat(64)
  const bookmarks: MetadataItem = {
    id: 'bookmarks', kind: 'browser-bookmarks', key: first, state: 'runtime-pending',
    browserSource: first, reason: 'dataRecovery.reason.browserSourceUnobserved', fields: [], generation: 1, source: 'trusted', actions: [],
  }
  const mods: MetadataItem = { ...bookmarks, id: 'mods', kind: 'browser-mod-preferences' }
  const draft: MetadataItem = { ...bookmarks, browserSource: second, id: 'draft', kind: 'browser-draft', key: `${second}:preview` }
  // 初始报告、修复回执与各次来源回读使用不同报表 ID。
  const browser: MetadataStatus = { ...report, items: [bookmarks, mods, draft] }
  const rebuilt: MetadataStatus = { ...browser, reportId: 'rebuilt' }
  // 同一次来源核对中，真实差异可审阅，未读记录只允许重试。
  const partial: MetadataStatus = { ...rebuilt, reportId: 'partial', mode: 'recovery', items: [
    { ...bookmarks, browserSource: undefined, state: 'changed', reason: null, actions: ['accept'] },
    { ...mods, state: 'unavailable', reason: 'dataRecovery.reason.browserSourceUnreadable' },
    draft,
  ] }
  const read: MetadataStatus = { ...partial, reportId: 'read', items: [
    ...partial.items.slice(0, 2), { ...draft, browserSource: undefined, state: 'consistent', reason: null },
  ] }
  const bridge = recoveryHost(browser)
  const safeRepair = vi.fn<MetadataBridge['safeRepair']>().mockResolvedValue({ value: {
    outcome: 'repaired', report: rebuilt, reportRebuilt: true, headResults: 0, unverifiedHeadResults: 0,
  } })
  const checkBrowserSource = vi.fn<NonNullable<MetadataBridge['checkBrowserSource']>>()
    .mockResolvedValueOnce({ value: { outcome: 'partial', report: partial } })
    .mockResolvedValueOnce({ value: { outcome: 'checked', report: read } })
    .mockResolvedValueOnce({ value: { outcome: 'unavailable' } })
  const { root } = await mountRecovery({ ...bridge, safeRepair, checkBrowserSource })
  await openRepair(root)
  // 两种动作共用一次确认；关闭确认框以前不能开始读档案。
  expect(root.querySelector('#metadata-confirm-help')?.textContent).toContain('浏览器来源各读取一次')
  expect(checkBrowserSource).not.toHaveBeenCalled()
  control(root, 'confirm').click()
  await vi.waitFor(() => expect(root.querySelector('#metadata-browser-source-result')?.getAttribute('data-outcome')).toBe('checked'))
  // 第二次读取只能基于第一次返回的新报告，不能沿用修复前快照。
  expect(checkBrowserSource.mock.calls).toEqual([[first, 'rebuilt'], [second, 'partial']])
  expect(root.querySelector('[data-browser-source-group]')).toBeNull()
  expect(receipt(root)).toContain('1 项一致')
  expect(row(root, bookmarks.kind, { key: first }).querySelector('input[value=accept]')).not.toBeNull()
  // 最近一次回执不是整批结果，必须在安全修复详情保留先前的部分结果。
  const firstResult = root.querySelector(`#metadata-safe-repair-result [data-browser-source-result="${first}"]`)!
  expect(firstResult.getAttribute('data-outcome')).toBe('partial')
  const retry = firstResult.querySelector<HTMLButtonElement>('[data-browser-source-check]')!
  await vi.waitFor(() => expect(retry.disabled).toBe(false))
  retry.click()
  await vi.waitFor(() => expect(firstResult.getAttribute('data-outcome')).toBe('unavailable'))
  // 重试以最新报告授权，不重放已经成功的另一来源。
  expect(checkBrowserSource).toHaveBeenNthCalledWith(3, first, 'read')
  expect(firstResult.textContent).toContain('确认原存储已连接且可以读取后重试')
  expect(bridge.plan).not.toHaveBeenCalled()
  expect(bridge.cancel).not.toHaveBeenCalled()
  expect(bridge.restart).not.toHaveBeenCalled()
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

// 本体不变时，只有指定代次的可信副本允许浏览修复入口。
const installationReport: MetadataStatus = { ...report, items: [{
  id: 'evidence', key: 'fixture-game/9', kind: 'installed-game', generation: 1, state: 'unavailable',
  source: 'trusted', actions: [], fields: [], repairableGameEvidence: true,
}] }

test('只在用户要求时修复指定安装的恢复副本，重新读回一致后显示成功', async () => {
  const before = installationReport
  const bridge = recoveryHost(before)
  const repairGameEvidence = vi.fn<MetadataBridge['repairGameEvidence']>()
    .mockResolvedValue({ value: { ...report, reportId: 'after', items: before.items.map(item => ({ ...item, state: 'consistent', repairableGameEvidence: undefined })) } })
  const { root } = await mountRecovery({ ...bridge, repairGameEvidence })
  // 真正的修复结果来自读回一致；不能以打开页面代替明确操作。
  const button = () => root.querySelector<HTMLButtonElement>('.issue-game-evidence')
  await vi.waitFor(() => expect(button()?.disabled).toBe(false))
  expect(repairGameEvidence).not.toHaveBeenCalled()
  expect(root.querySelector('.issue-game-verify')).toBeNull()
  button()!.click()
  await vi.waitFor(() => expect(root.querySelector('#metadata-game-evidence-result')?.textContent).toContain('已修复并读回核验'))
  expect(repairGameEvidence).toHaveBeenCalledWith('fixture-game/9', 'before')
  expect(button()).toBeNull()
  expect(bridge.plan).not.toHaveBeenCalled()
})

test('补回部分副本中断时保留异常，不把已完成一份说成整项修好', async () => {
  // 宿主故障同时含面向用户的计数和不应公开的诊断原文。
  const repairGameEvidence = vi.fn<MetadataBridge['repairGameEvidence']>().mockResolvedValue({
    errorCode: 'METADATA_GAME_EVIDENCE_PARTIAL', error: 'private native error', errorParams: { completed: '1' },
  })
  const { root } = await mountRecovery({ ...recoveryHost(installationReport), repairGameEvidence })
  const button = () => root.querySelector<HTMLButtonElement>('.issue-game-evidence')
  await vi.waitFor(() => expect(button()?.disabled).toBe(false))
  button()!.click()
  await vi.waitFor(() => expect(notice('本次已核验的副本数：1。')).toBeDefined())
  expect(button()?.disabled).toBe(true)
  expect(root.querySelector('#metadata-game-evidence-result')).toBeNull()
  expect(root.textContent).not.toContain('private native error')
})

// 同路径不代表原件身份；只有再次读取能更新可操作状态。
test('同名目录不是原安装时只允许重新核对，不提供写入或下载', async () => {
  const metadata = recoveryHost({ ...installationReport, items: installationReport.items.map(item => ({
    ...item, repairableGameEvidence: undefined, reason: 'dataRecovery.reason.gameDirectory',
  })) })
  const { root } = await mountRecovery(metadata)
  const action = () => root.querySelector<HTMLButtonElement>('.issue-game-recheck')
  await vi.waitFor(() => expect(action()?.disabled).toBe(false))
  expect(root.querySelector('.issue-game-evidence,.managed-repair-apply,.managed-repair-preview')).toBeNull()
  action()!.click()
  await vi.waitFor(() => expect(metadata.check).toHaveBeenCalledOnce())
  expect(metadata.plan).not.toHaveBeenCalled()
})
