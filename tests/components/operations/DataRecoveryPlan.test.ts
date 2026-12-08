import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataItem, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { button, notice } from './dom'
import { control, option, row } from './recoveryFixtures'
import { confirmation, gameConfig, host, missing, mount, planItems, profile, queued, report } from './recoveryReportFixtures'

test('等待退出重开与证据不足分别说明，不给出覆盖、保留或重启待办', async () => {
  // 同一报告同时展示待重启核对和证据不足，不能用一个不可操作的总提示代替。
  const receiptGroup = 'a'.repeat(64)
  const waiting: MetadataItem = { ...gameConfig, receiptGroup, receiptState: 'awaitingCheck', actions: [] }
  const insufficient: MetadataItem = { ...profile, state: 'consistent', receiptGroup: 'b'.repeat(64), receiptState: 'unavailable', actions: [] }
  const metadata = host({ ...report, items: [waiting, insufficient] })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('#metadata-receipt-awaiting-check')?.textContent).toContain('完全退出启动器，再重新打开'))
  expect(root.querySelector('#metadata-receipt-awaiting-check')?.textContent).toContain('不要重复保存')
  expect(root.querySelector('#metadata-receipt-unavailable')?.textContent).toContain('暂不能手动处理')
  expect(row(root, waiting.kind).textContent).toContain('等待退出后核对')
  expect(row(root, insufficient.kind).textContent).toContain('保存证据不足')
  // 缺少确认依据时连方向控件都不生成，也不能据此创建重启待办。
  expect(root.querySelector('tr[data-receipt-state] input')).toBeNull()
  expect(control(root, 'plan')).toBeNull()
  expect(control(root, 'restart')).toBeNull()
  expect(metadata.plan).not.toHaveBeenCalled()
  expect(metadata.restart).not.toHaveBeenCalled()
})

test('跨业务卡片的同组冲突能跳到一致成员；整组手选，保留不写，返回和撤选不保存', async () => {
  // 同一收据跨数据库与浏览器项目；备份来源不算收据中的第三个成员。
  const receiptGroup = '9'.repeat(64)
  const changed: MetadataItem = { ...gameConfig, receiptGroup, receiptState: 'conflict' }
  const kept: MetadataItem = {
    ...profile, id: 'history', kind: 'download-history-state', key: 'history', state: 'consistent',
    receiptGroup, receiptState: 'conflict', actions: ['keep'],
  }
  const backup: MetadataItem = { ...gameConfig, id: 'game-backup', source: 'backup', actions: [] }
  const metadata = host({ ...report, items: [changed, kept, backup] })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('#metadata-receipt-conflicts')).not.toBeNull())

  const checklist = root.querySelector('#metadata-receipt-conflicts')!
  const changedRow = row(root, changed.kind), keptRow = row(root, kept.kind)
  // 组号只供确认宿主收据成员，不属于可展示的诊断内容。
  expect(checklist.textContent).toContain('第 1 组 · 已选 0 / 2 项')
  expect(checklist.textContent).toContain('启动器游戏配置: demo')
  expect(checklist.textContent).toContain('下载历史可见性: history')
  expect(root.textContent).not.toContain(receiptGroup)
  expect(row(root, changed.kind, { source: 'backup' }).querySelector('input')).toBeNull()
  expect(option(changedRow, 'restore').checked).toBe(false)
  expect(option(keptRow, 'keep').checked).toBe(false)
  expect(option(keptRow, 'restore')).toBeNull()

  // 特意先折叠目标分组，验证从核对清单跳转能展开实际成员。
  const browser = root.querySelector<HTMLButtonElement>('[data-recovery-group="browser"] .recovery-group__trigger')!
  expect(browser.getAttribute('aria-expanded')).toBe('true')
  browser.click()
  await nextTick()
  expect(browser.getAttribute('aria-expanded')).toBe('false')
  button(checklist, '下载历史可见性: history').click()
  await nextTick()
  expect(browser.getAttribute('aria-expanded')).toBe('true')

  // 单项授权不构成整组确认，不能预先发送一个部分计划。
  option(changedRow, 'restore').click()
  await nextTick()
  expect(control(root, 'plan').disabled).toBe(true)
  expect(root.querySelector('#metadata-receipt-incomplete')?.textContent).toContain('不能只保存半组')
  control(root, 'plan').click()
  expect(root.querySelector('#metadata-confirmation[open]')).toBeNull()
  expect(metadata.plan).not.toHaveBeenCalled()

  // 未变化项只能保留，不应该为凑齐整组而重写值。
  option(keptRow, 'keep').click()
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('保留当前值 — 下载历史可见性: history')
  expect(dialog.textContent).toContain('不会重新写入它')
  expect(dialog.textContent).toContain('待办尚未开始应用时，可以取消')
  control(dialog, 'confirm-back').click()
  expect(dialog.open).toBe(false)
  expect(metadata.plan).not.toHaveBeenCalled()
  // 确认框返回后仍可以撤选，下一次审阅必须重新判断全组是否齐全。
  option(keptRow, 'skip').click()
  await nextTick()
  expect(option(keptRow, 'keep').checked).toBe(false)
  expect(control(root, 'plan').disabled).toBe(true)
  option(keptRow, 'keep').click()
  await nextTick()
  await confirmation(root, 'plan')
  control(dialog, 'confirm').click()
  // 恢复与保留必须使用宿主各成员的标识与独立动作。
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [
    { id: changed.id, action: 'restore' }, { id: kept.id, action: 'keep' },
  ] })
})

test('取消和重启以宿主待办为准，取消重启确认不触发宿主操作', async () => {
  // 首次打开即有宿主待办，与后面重新提交的待办不共享选择。
  const metadata = host(queued)
  metadata.plan.mockResolvedValueOnce({
    value: { ...queued, planProgress: { scope: 'items', phase: 'queued', items: planItems.slice(0, 1) } },
  })
  const cancel = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  metadata.cancel.mockReturnValueOnce(cancel.promise)
  // 挂起取消回执，确认页面不根据本地点击乐观清空待办。
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  expect(control(root, 'plan')).toBeNull()
  expect(root.querySelector('#metadata-plan-progress')?.textContent).toContain('已排队')
  // 重启确认仍针对已排队的计划，打开和返回不会请求宿主重启。
  expect(control(root, 'cancel').disabled).toBe(false)
  const dialog = await confirmation(root, 'restart')
  expect(dialog.textContent).toContain('重新核对已保存的待办')
  button(dialog, '返回').click()
  expect(metadata.restart).not.toHaveBeenCalled()

  control(root, 'cancel').click()
  await nextTick()
  expect(metadata.cancel).toHaveBeenCalledExactlyOnceWith()
  expect(control(root, 'cancel').disabled).toBe(true)
  // 取消尚未确认时仍持有待办，不能与重启同时发出。
  expect(control(root, 'restart').disabled).toBe(true)
  cancel.resolve({ value: report })
  // 回执确认取消后清掉原来的选择，再用当前报告重新提交。
  await vi.waitFor(() => expect(control(root, 'restart')).toBeNull())
  expect(option(row(root, 'config-game'), 'skip').checked).toBe(true)
  option(row(root, 'config-game'), 'restore').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  control(await confirmation(root, 'restart'), 'confirm').click()
  expect(metadata.restart).toHaveBeenCalledExactlyOnceWith()
})

test.each([
  ['configReadOnly', '启动器的配置位置当时以只读方式挂载。'],
  ['targetSpaceInsufficient', '一个恢复目标的可用空间不足，或无法容纳更多文件。请释放存储空间或检查目标位置的配额，然后重启以重试此待办。'],
])('上次的阻碍 %s 不会锁死尚未开始的待办', async (blocker, reason) => {
  // 只读和空间不足是前次阻碍，不表示本次已经开始发布。
  const metadata = host({ ...queued, planProgress: {
    scope: 'items', phase: 'queued', items: planItems, blocker: `dataRecovery.reason.${blocker}`,
  } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-phase="queued"]')?.textContent)
    .toContain(`上次应用待办遇到的问题：${reason}`))
  expect(control(root, 'cancel').disabled).toBe(false)
  expect(control(root, 'restart').disabled).toBe(false)
})

test('按上次逐项核对结果展示部分进度，只有宿主的最终回执表示恢复完成', async () => {
  // 真实的发布状态可同时含已核对和未核对的项目，且当前盘况仍可能变化。
  const publishing: MetadataStatus = { ...queued, planProgress: {
    scope: 'items', phase: 'publishing', items: [planItems[0]!, { ...planItems[1]!, verified: true }],
    blocker: 'dataRecovery.reason.targetSpaceInsufficient',
  } }
  // 全部项目已核对也必须等待最终结算回执。
  const checkedItems = planItems.slice(0, 2).map(item => ({ ...item, verified: true }))
  const awaiting: MetadataStatus = { ...report, pending: true, planProgress: { scope: 'items', phase: 'settling', items: checkedItems } }
  const settledAt = 1712345000456
  const settled: MetadataStatus = {
    ...report, planProgress: { scope: 'items', phase: 'settled', items: checkedItems, settledAt },
  }
  // 延迟第一次复查，使重启锁定可以独立于计划阶段观测。
  const refresh = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  const metadata = host(publishing)
  metadata.check
    .mockReturnValueOnce(refresh.promise)
    .mockResolvedValueOnce({ value: awaiting })
    .mockResolvedValueOnce({ error: 'offline check failed', operationId: 'check-offline' })
    .mockResolvedValueOnce({ value: settled })
  metadata.restart.mockResolvedValueOnce({ error: 'native restart failed', operationId: 'restart-offline' })
  const { root, pinia } = await mount(metadata)
  const plan = (phase: string) => root.querySelector(`#metadata-plan-progress[data-phase="${phase}"]`)
  const started = await vi.waitFor(() => {
    expect(plan('publishing')?.textContent).toContain('已开始应用')
    return plan('publishing')!
  })
  // 核验状态绑定对象身份，避免将同一个游戏的配置与启动档案互换。
  expect(started.querySelector('[data-kind="game_launch_profiles"][data-key="demo"][data-verified="true"]')?.textContent)
    .toMatch(/游戏启动配置: demo\s*上次核对通过/)
  const unconfirmed = started.querySelector('[data-kind="config-game"][data-key="demo"][data-verified="false"]')
  expect(unconfirmed?.textContent).toMatch(/启动器游戏配置: demo\s*尚未确认/)
  expect(started.textContent).toContain('不代表当前数据状态')
  expect(control(root, 'cancel').disabled).toBe(true)
  expect(control(root, 'restart').disabled).toBe(false)
  // 程序派发的点击也必须经过保护；不能只靠原生禁用防止取消。
  control(root, 'cancel').dispatchEvent(new Event('click', { bubbles: true }))
  expect(metadata.cancel).not.toHaveBeenCalled()

  // 切换语言后保留同一份回执、阻碍及项目状态。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(started.textContent).toContain('Started applying')
  expect(started.textContent).toContain('Some data may already have changed')
  const retry = 'Last recovery attempt: A recovery destination did not have enough free space or capacity for new files. Free up storage or check the destination’s quota, then restart to retry the pending plan.'
  expect(started.textContent).toContain(retry)
  expect(unconfirmed?.textContent).toContain('Not yet confirmed')
  control(root, 'check').click()
  await vi.waitFor(() => expect(control(root, 'restart').disabled).toBe(true))
  refresh.resolve({ value: { ...publishing, reportId: 'refreshed' } })
  await vi.waitFor(() => expect(control(root, 'restart').disabled).toBe(false))
  expect(plan('publishing')?.textContent).toContain(retry)
  // 下一份回执替换旧阻碍；不应因每项已有核验结果而提前结算。
  control(root, 'check').click()
  await vi.waitFor(() => expect(plan('settling')?.textContent).toContain('Awaiting final check'))
  expect(plan('settling')?.textContent).not.toContain('Last recovery attempt')
  expect(plan('settled')).toBeNull()
  expect(plan('settling')?.querySelector('[data-verified="false"]')).toBeNull()
  expect(control(root, 'cancel').disabled).toBe(true)

  // 重启请求失败不证明待办已撤销或已完成，先通过新的检查复核。
  control(await confirmation(root, 'restart'), 'confirm').click()
  await vi.waitFor(() => expect(notice('Couldn’t request a restart. Check again to see whether the plan is still pending. [Diagnostic restart-offline]')).toBeDefined())
  expect(metadata.restart).toHaveBeenCalledExactlyOnceWith()
  expect(control(root, 'restart').disabled).toBe(true)
  expect(plan('settled')).toBeNull()

  control(root, 'check').click()
  await vi.waitFor(() => expect(notice('Couldn’t finish the consistency check. [Diagnostic check-offline]')).toBeDefined())
  expect(plan('settling')).not.toBeNull()
  expect(plan('settled')).toBeNull()
  // 只有最终回执携带完成时间，失败的读写不能生成完成提示。
  control(root, 'check').click()
  await vi.waitFor(() => expect(plan('settled')?.textContent).toContain('Recovery completed'))
  expect(plan('settled')?.textContent).toContain(new Date(settledAt).toLocaleString('en'))
  expect(control(root, 'cancel')).toBeNull()
  expect(control(root, 'restart')).toBeNull()
})

test('有未核验私有设置的已结算恢复不会显示全部通过，重新打开仍保留该结果', async () => {
  // 业务项已经一致仍可能只有公开字段得到核验。
  const current = [gameConfig, missing].map(item => ({ ...item, state: 'consistent', actions: [] }))
  const items = [
    { ...planItems[0]!, verified: true, privateFieldsUnverified: true as const },
    { ...planItems[2]!, verified: true },
  ]
  const settled: MetadataStatus = {
    ...report, items: current, pending: false, mode: 'normal',
    planProgress: { scope: 'items', phase: 'settled', items, settledAt: 1712345000456 },
  }
  const metadata = host(settled)
  metadata.status.mockResolvedValueOnce({
    value: { ...settled, pending: true, planProgress: { scope: 'items', phase: 'settling', items } },
  })
  const { root, pinia } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-phase="settling"]')).not.toBeNull())
  control(root, 'check').click()
  const receipt = (page: ParentNode) => page.querySelector('#metadata-plan-progress[data-phase="settled"]')
  await vi.waitFor(() => expect(receipt(root)?.textContent).toContain('公开游戏设置已核验，但私有设置未确认'))
  expect(receipt(root)?.querySelector('[data-key="demo"]')?.textContent).toContain('公开数据已核验，私有设置未确认')
  expect(receipt(root)?.querySelector('[data-key="another-game"]')?.textContent).toContain('上次核对通过')
  expect(root.textContent).not.toContain('恢复已完成')
  expect(root.textContent).not.toContain('全部一致')

  // 新挂载从宿主恢复摘要，不依赖旧窗口的内存或当前语言。
  const reopened = await mount(metadata)
  await vi.waitFor(() => expect(receipt(reopened.root)?.textContent).toContain('公开数据已核验，私有设置未确认'))
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(reopened.pinia).update(['language', 'en'])
  expect(receipt(reopened.root)?.textContent).toContain('Public data verified · Private settings not confirmed')
  expect(receipt(reopened.root)?.textContent).toContain('Passed last check')
  expect(reopened.root.textContent).not.toContain('Recovery completed')
  expect(reopened.root.textContent).not.toContain('All consistent')
})

test('旧待办没有进度证据时仍可重启，但不能取消；没有待办不等于恢复成功', async () => {
  // 老待办没有逐项进度，仍可显式重启但不能猜测可取消。
  const metadata = host({ ...report, pending: true })
  metadata.restart.mockResolvedValueOnce({ value: { ...report, planProgress: null } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-phase="unknown"]')?.textContent).toContain('进度不明'))
  expect(control(root, 'cancel').disabled).toBe(true)
  expect(control(root, 'restart').disabled).toBe(false)
  control(root, 'cancel').dispatchEvent(new Event('click', { bubbles: true }))
  expect(metadata.cancel).not.toHaveBeenCalled()

  // 重启回执没有计划时只清掉待办，不自动补出完成记录。
  control(await confirmation(root, 'restart'), 'confirm').click()
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress')).toBeNull())
  expect(metadata.restart).toHaveBeenCalledOnce()
  expect(root.textContent).not.toContain('恢复已完成')
})
