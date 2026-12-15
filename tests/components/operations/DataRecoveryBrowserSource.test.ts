import { expect, test, vi } from 'vitest'
import { defineComponent, h, nextTick, ref } from 'vue'
import DataRecoverySettings from '@/components/settings/maintenance/DataRecoverySettings.vue'
import { provideRecoveryCheck } from '@/composables/settings/useRecoveryCheck'
import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import type { MetadataBridge } from '@/desktop/metadata'
import { mountSurface } from '../support/mount'
import { control, mountRecovery, option, recoveryHost, row } from './recoveryFixtures'
import { confirmation } from './recoveryReportFixtures'

// 使用不同来源摘要及同源不同角色，检验分组边界而不暴露地址。
const origin = 'a'.repeat(64)
const otherOrigin = 'b'.repeat(64)
const bookmarks: MetadataItem = {
  id: 'bookmarks', kind: 'browser-bookmarks', key: origin, state: 'runtime-pending', generation: 2,
  source: 'trusted', browserSource: origin, reason: 'dataRecovery.reason.browserSourceUnobserved', fields: [], actions: [],
}
// 旧报告与上次已读到差异分别要求重读，均不带覆盖权限。
const mods: MetadataItem = { ...bookmarks, id: 'mods', kind: 'browser-mod-preferences', reason: 'dataRecovery.reason.browserSourceNeedsRecheck' }
const draft: MetadataItem = { ...bookmarks, id: 'draft', kind: 'browser-draft', key: `${origin}:game:demo` }
const other: MetadataItem = { ...bookmarks, id: 'other', key: otherOrigin, browserSource: otherOrigin, reason: 'dataRecovery.reason.browserSourceRecheck' }
const initial: MetadataStatus = {
  reportId: 'before', directory: '/test/Metadata', startedAt: null, closedAt: null, interrupted: false,
  mode: 'normal', consistency: 'waiting', pending: false, items: [bookmarks, mods, draft, other],
}
const matching = (item: MetadataItem): MetadataItem => ({ ...item, browserSource: undefined, state: 'consistent', reason: null })
const group = (root: ParentNode, digest = origin) => root.querySelector(`[data-browser-source-group="${digest}"]`)!
const action = (root: ParentNode) => root.querySelector<HTMLButtonElement>('[data-browser-source-check]')!
const result = (root: ParentNode) => root.querySelector<HTMLElement>('#metadata-browser-source-result')!

test('启动观察结算后才使用有效报告核对历史来源', async () => {
  const starting = ref(true)
  let published = initial
  const bridge = recoveryHost(initial)
  // 宿主读取时冻结当前报告，后续发布不能更新先前的回执。
  bridge.status.mockImplementation(async () => ({ value: published }))
  const checkBrowserSource = vi.fn<NonNullable<MetadataBridge['checkBrowserSource']>>(async (_origin, reportId) => ({
    value: reportId === published.reportId
      ? { outcome: 'checked', report: { ...published, items: published.items.map(matching) } }
      : { outcome: 'unavailable' },
  }))
  const metadata = { ...bridge, checkBrowserSource }
  const page = defineComponent(() => {
    provideRecoveryCheck(metadata, { starting, pending: ref(false), onResult() {} })
    return () => h(DataRecoverySettings)
  })
  const { root } = await mountSurface(page, { globals: { ssmt4Desktop: { metadata } } })
  await nextTick()
  // 浏览器启动观测会在原生端另发报告，旧报告即使结构完整也没有本轮的核对授权。
  published = { ...initial, reportId: 'published-by-startup' }
  starting.value = false
  await vi.waitFor(() => expect(action(group(root))?.disabled).toBe(false))
  action(group(root)).click()
  await nextTick()
  expect(checkBrowserSource).toHaveBeenCalledExactlyOnceWith(origin, published.reportId)
  await vi.waitFor(() => expect(result(root)?.dataset.outcome).toBe('checked'))
  // 页面只读取一次状态，没有为修复这次竞态而发起额外的人工检查。
  expect(bridge.status).toHaveBeenCalledTimes(1)
  expect(bridge.check).not.toHaveBeenCalled()
})

test('同源可信记录只需一次读取，一致项退出待核对，旧差异只能按新读回选择', async () => {
  // 本轮读回的一致结果只清除本来源，另一来源仍保留重读入口。
  const bridge = recoveryHost(initial)
  const afterFirst: MetadataStatus = { ...initial, reportId: 'first-read', items: [matching(bookmarks), matching(mods), matching(draft), other] }
  const changed: MetadataItem = { ...other, browserSource: undefined, state: 'changed', reason: null, actions: ['accept', 'restore'] }
  const afterSecond: MetadataStatus = { ...afterFirst, reportId: 'second-read', mode: 'recovery', items: [...afterFirst.items.slice(0, 3), changed] }
  const checkBrowserSource = vi.fn<NonNullable<MetadataBridge['checkBrowserSource']>>()
    .mockResolvedValueOnce({ value: { outcome: 'checked', report: afterFirst } })
    .mockResolvedValueOnce({ value: { outcome: 'checked', report: afterSecond } })
  const { root } = await mountRecovery({ ...bridge, checkBrowserSource })
  await vi.waitFor(() => expect(group(root)).not.toBeNull())
  // 等待读取按来源计数，不占用逐项异常或未结运行操作的提示。
  expect(root.querySelector('#recovery-overview-heading')?.textContent?.trim()).toBe('等待复查')
  expect(root.querySelector('.health-panel')?.textContent).toMatch(/待关注\s*0\s*2 项待复查/)
  expect(root.querySelector('.exception-panel .issue-item')).toBeNull()
  expect(root.textContent).not.toContain('有未结运行操作')
  for (const label of ['常用网址', '浏览器 Mod 偏好', '浏览器游戏设置草稿']) expect(group(root).textContent).toContain(label)
  // 旧报告在明细解释为何要重读，但仍由当前窗口执行读取。
  const legacyDetails = row(root, mods.kind, { key: mods.key }).querySelector('.details-cell')!
  expect(legacyDetails.textContent).toContain('旧报告未区分尚未读取和读取失败')
  expect(action(legacyDetails).disabled).toBe(false)
  const otherRow = row(root, other.kind, { key: other.key })
  expect(otherRow.textContent).toContain('此前核对曾发现差异')
  expect(otherRow.querySelector('fieldset')).toBeNull()

  // 读取不需恢复确认，也不隐式提交变更。
  action(group(root)).click()
  await vi.waitFor(() => expect(result(root)?.dataset.outcome).toBe('checked'))
  expect(checkBrowserSource).toHaveBeenCalledExactlyOnceWith(origin, 'before')
  expect(root.querySelector('#metadata-confirmation[open]')).toBeNull()
  expect(group(root)).toBeNull()
  expect(action(legacyDetails)).toBeNull()
  expect(result(root).textContent).toContain('3 项一致')
  expect(result(root).textContent).toContain('本窗口最近一次来源核对')
  expect(group(root, otherOrigin)).not.toBeNull()

  // 只有已读回的差异提供决策；提交绑定到本轮报告而非旧快照。
  action(otherRow).click()
  await vi.waitFor(() => expect(option(otherRow, 'accept')).not.toBeNull())
  expect(checkBrowserSource).toHaveBeenNthCalledWith(2, otherOrigin, 'first-read')
  expect(group(root, otherOrigin)).toBeNull()
  expect(bridge.plan).not.toHaveBeenCalled()
  expect(bridge.restart).not.toHaveBeenCalled()
  option(otherRow, 'accept').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  expect(bridge.plan).toHaveBeenCalledExactlyOnceWith({ reportId: 'second-read', items: [{ id: changed.id, action: 'accept' }] })
})

test('真实读失败不冒充未观测或缺失，并可用新报告重试，不触碰排队中的计划', async () => {
  // 部分失败与没有观测不同，不能把已归类的读失败当成缺失。
  const queued: MetadataStatus = { ...initial, consistency: 'pendingPlan', pending: true, items: [bookmarks, mods] }
  const unreadable: MetadataItem = { ...mods, state: 'unavailable', reason: 'dataRecovery.reason.browserSourceUnreadable' }
  const partial: MetadataStatus = { ...queued, reportId: 'partial', items: [matching(bookmarks), unreadable] }
  const bridge = recoveryHost(queued)
  const checkBrowserSource = vi.fn<NonNullable<MetadataBridge['checkBrowserSource']>>()
    .mockResolvedValueOnce({ value: { outcome: 'partial', report: partial } })
    .mockResolvedValueOnce({ value: { outcome: 'busy' } })
    .mockResolvedValueOnce({ value: { outcome: 'checked', report: { ...partial, reportId: 'read', items: queued.items.map(matching) } } })
  const { root } = await mountRecovery({ ...bridge, checkBrowserSource })
  await vi.waitFor(() => expect(action(group(root))?.disabled).toBe(false))
  action(group(root)).click()
  await vi.waitFor(() => expect(result(root)?.dataset.outcome).toBe('partial'))
  expect(group(root)).toBeNull()
  expect(result(root).textContent).toContain('1 项一致，0 项有差异可处理，1 项仍待确认')
  expect(root.querySelector(`[data-issue-kind="${mods.kind}"]`)?.textContent).toContain('无法完整读取或验证')
  const readFailure = row(root, mods.kind, { key: mods.key })
  // 读取失败没有写入选项，重试应继续定位同一来源。
  expect(readFailure.querySelector('input[value=accept]')).toBeNull()
  expect(action(readFailure).textContent).toContain('重试')

  // 忙碌无新报告，不能推进报表 ID 或复用上轮成功计数。
  action(result(root)).click()
  await vi.waitFor(() => expect(result(root)?.dataset.outcome).toBe('busy'))
  expect(result(root).textContent).not.toContain('项一致')
  expect(result(root).textContent).toContain('请等其他操作完成后重试')
  expect(action(readFailure).disabled).toBe(false)
  action(readFailure).click()
  await vi.waitFor(() => expect(result(root)?.dataset.outcome).toBe('checked'))
  expect(checkBrowserSource.mock.calls).toEqual([[origin, 'before'], [origin, 'partial'], [origin, 'partial']])
  expect(root.querySelector('#recovery-overview-heading')?.textContent).toContain('待办')
  // 只读核对不能接管另一个待办，也不是通用状态刷新。
  expect(bridge.plan).not.toHaveBeenCalled()
  expect(bridge.cancel).not.toHaveBeenCalled()
  expect(bridge.restart).not.toHaveBeenCalled()
  expect(bridge.check).not.toHaveBeenCalled()
})

test('回执、非可信项、可选恢复、非来源键和离线原因不混入来源核对', async () => {
  // 回执和备份行即便键形状正确，也不是当前窗口的可信来源。
  const offline: MetadataItem = { ...mods, browserSource: undefined, browserOffline: true, reason: 'dataRecovery.reason.browserOfflineRequired', state: 'unavailable' }
  const versioned: MetadataItem[] = [
    { ...draft, browserSource: undefined, id: 'active-receipt', receiptGroup: '1'.repeat(64), receiptState: 'awaitingCheck' },
    { ...draft, browserSource: undefined, id: 'non-trusted', key: `${origin}:preview`, source: 'backup' },
    { ...draft, browserSource: undefined, id: 'actions', key: `${origin}:game:with-action`, actions: ['restore'] },
    { ...draft, browserSource: undefined, id: 'invalid-key', key: `${origin}:unknown` },
  ]
  const bridge = recoveryHost({ ...initial, items: [bookmarks, offline, ...versioned] })
  const checkBrowserSource = vi.fn<NonNullable<MetadataBridge['checkBrowserSource']>>()
  const metadata = { ...bridge, checkBrowserSource }
  const { root } = await mountRecovery(metadata)
  await vi.waitFor(() => expect(group(root)).not.toBeNull())
  expect(group(root).textContent).toContain('常用网址')
  expect(group(root).textContent).not.toMatch(/草稿|偏好/)
  expect(root.querySelector('#metadata-receipt-awaiting-check')).not.toBeNull()
  // 救援窗口走独占离线通道，不提供普通窗口的原档案核对。
  const temporary = await mountSurface(DataRecoverySettings, { globals: { ssmt4Desktop: { metadata, recovery: true } } })
  await vi.waitFor(() => expect(temporary.root.querySelector('.issue-browser-offline')).not.toBeNull())
  expect(action(temporary.root)).toBeNull()
  expect(checkBrowserSource).not.toHaveBeenCalled()
})
