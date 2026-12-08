import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import SettingsView from '@/views/SettingsView.vue'
import type { MetadataItem, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'
import { control, mountRecovery, recoveryHost, row } from './recoveryFixtures'

// 正常报告不含组件故障；凭据提示仍可在同一页面单独展开。
const healthy: MetadataStatus = {
  reportId: 'healthy', directory: '/test/Metadata', startedAt: null, closedAt: null, interrupted: null,
  mode: 'normal', pending: false, items: [],
}
// 覆盖已登记的权限和原因，管理入口随宿主返回的稳定组件键变化。
const failures = [
  ['proton', 'componentVolume', '请挂载原存储卷'],
  ['dxvk', 'componentDirectory', '请将原安装目录放回原位'],
  ['vkd3d', 'componentReceipt', '原安装收据缺失或已改变'],
] as const
const components = failures.map(([section, reason]): MetadataItem => ({
  id: section, kind: 'installed-component', key: `${section}/version`, state: 'unavailable', fields: [], generation: 1,
  reason: `dataRecovery.reason.${reason}`, actions: [],
}))
const blocked: MetadataStatus = { ...healthy, reportId: 'blocked', mode: 'recovery', items: components }

// 即使缓存报告仍携带旧状态，凭据也没有可选恢复方向。
test.each(['excluded', 'unavailable'])('凭据状态 %s 只展示说明，不算关注或还原候选', async state => {
  const credential: MetadataItem = {
    id: 'credential', kind: 'credential', key: 'Nexus API key', state, fields: [], generation: 0,
    // 除了当前语义键，也接收旧报告携带的原始原因，但两者都不可还原。
    reason: state === 'excluded' ? 'dataRecovery.reason.credentialExcluded' : 'Excluded from recovery; configure separately if needed',
    actions: ['restore'],
  }
  const { root } = await mountRecovery(recoveryHost({ ...healthy, items: [credential] }))
  await vi.waitFor(() => expect(control(root, 'toggle-groups')).not.toBeNull())
  control(root, 'toggle-groups').click()
  await nextTick()
  const item = row(root, 'credential')
  expect(item.querySelector('.state-badge')?.textContent).toContain('不纳入恢复')
  expect(item.textContent).toContain('凭据不会写入恢复副本。')
  // 排除项也不是通过校验的对象，不能给仅含排除项的分组标绿。
  expect(root.textContent).not.toMatch(/需关注|全部一致/)
  expect(root.querySelector('.row--attention, .badge-warning, #metadata-plan, input')).toBeNull()
})

test('未核验的组件可重新校验并前往管理设置，不提供还原或接受', async () => {
  const metadata = recoveryHost(blocked)
  const checked = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  metadata.check.mockReturnValueOnce(checked.promise)
  const { root, router } = await mountSurface(SettingsView, {
    path: '/settings?section=data-recovery', globals: { ssmt4Desktop: { metadata, recovery: true, databaseReady: true } },
  })
  await vi.waitFor(() => expect(row(root, 'installed-component', { key: 'dxvk/version' })).not.toBeNull())
  // 三种故障始终指向其所属管理页，不通过差异字段猜测组件类型。
  for (const [section, , text] of failures) {
    const item = row(root, 'installed-component', { key: `${section}/version` })
    expect(item.textContent).toContain(text)
    expect(item.querySelector('a')?.getAttribute('href')).toBe(`/settings?section=${section}`)
    expect(item.querySelector('input')).toBeNull()
  }
  const dxvk = row(root, 'installed-component', { key: 'dxvk/version' })
  button(dxvk, '重新校验').click()
  await nextTick()
  // 同一条校验进行中，页头和行内控件不会重复发出请求。
  expect(button(dxvk, '重新校验').disabled).toBe(true)
  expect(button(dxvk, 'DXVK管理').disabled).toBe(true)
  expect(control(root, 'check').disabled).toBe(true)
  expect(metadata.check).toHaveBeenCalledTimes(1)
  // 未登记的底层 I/O 诊断必须原样显示，不因新增翻译映射而丢失。
  checked.resolve({ value: { ...blocked, items: [{ ...components[1]!, reason: '原始 I/O 诊断' }] } })
  await vi.waitFor(() => expect(dxvk.textContent).toContain('原始 I/O 诊断'))
  // 校验结算后管理链接才恢复原来的导航，不会先生成组件恢复待办。
  dxvk.querySelector<HTMLAnchorElement>('a')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.query.section).toBe('dxvk'))
  expect(root.querySelector('#settings-page-heading')?.textContent).toBe('DXVK管理')
  expect(metadata.plan).not.toHaveBeenCalled()
})

// 启动异常仅提示一次；点击入口或查看异常处理页后，即使异常仍在也不再反复弹出。
test('启动异常通知支持打开异常处理，进入并离开处理页后不再反复提醒', async () => {
  const metadata = recoveryHost(blocked)
  metadata.check.mockResolvedValueOnce({ value: blocked })
  const { root, router } = await mountSurface(App, {
    path: '/about',
    globals: { ssmt4Desktop: { metadata, recovery: true, startupIssue: true } },
  })
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeDefined())
  const card = notice('部分数据需要处理')!
  // 通知保留关闭按钮和快捷入口，不再强制常驻锁死。
  expect(card.querySelector('.el-notification__closeBtn')).not.toBeNull()
  card.querySelector<HTMLButtonElement>('#data-recovery-startup + button')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.query.section).toBe('data-recovery'))
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeUndefined())
  await vi.waitFor(() => expect(control(root, 'check').disabled).toBe(false))
  control(root, 'check').click()
  await vi.waitFor(() => {
    expect(metadata.check).toHaveBeenCalledTimes(1)
    expect(control(root, 'check').disabled).toBe(false)
  })
  // 离开处理页后，同一启动异常不再重新常驻弹出。
  await router.push('/about')
  await nextTick()
  expect(notice('部分数据需要处理')).toBeUndefined()
})

// 手动关闭后通知彻底收起，不因旧重挂机制原地复活，也不再重复提醒。
test('启动异常通知支持手动点击关闭，关闭后不复活也不再弹出', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost(blocked)
  const { router } = await mountSurface(App, {
    path: '/about',
    globals: { ssmt4Desktop: { metadata, recovery: true, startupIssue: true } },
  })
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeDefined())
  notice('部分数据需要处理')!.querySelector<HTMLElement>('.el-notification__closeBtn')!.click()
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeUndefined())
  // 推进定时器确认不会触发旧的 remount 复活逻辑。
  await vi.advanceTimersByTimeAsync(200)
  await router.push('/settings?section=appearance')
  await nextTick()
  expect(notice('部分数据需要处理')).toBeUndefined()
})

// 未手动关闭时沿用 4.5 秒倒计时自动收起，后续切页也不再重复弹出。
test('启动异常通知倒计时结束后自动关闭，后续切页不再重复弹出', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost(blocked)
  const { router } = await mountSurface(App, {
    path: '/about',
    globals: { ssmt4Desktop: { metadata, recovery: true, startupIssue: true } },
  })
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeDefined())
  await vi.advanceTimersByTimeAsync(4600)
  await vi.waitFor(() => expect(notice('部分数据需要处理')).toBeUndefined())
  await router.push('/settings?section=appearance')
  await nextTick()
  expect(notice('部分数据需要处理')).toBeUndefined()
})
