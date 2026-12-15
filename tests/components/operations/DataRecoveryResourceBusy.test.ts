import { IDBFactory } from 'fake-indexeddb'
import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import type { MetadataItem, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { withStartupNotices } from '@/shared/metadataStatus'
import { mountSurface } from '../support/mount'
import { notice } from './dom'
import { control, mountRecovery, option, recoveryHost, row } from './recoveryFixtures'
import { unobservedBrowser } from './recoveryReportFixtures'

// 交付清单只在资源锁释放后才返回实际的比较结果。
const resourcePending: MetadataItem = {
  id: 'resource-game', kind: 'resource-manifests', key: 'game:example', state: 'runtime-pending',
  fields: [], actions: [], generation: 1, reason: 'dataRecovery.reason.resourceBusy',
}
const waitingReport: MetadataStatus = {
  reportId: 'waiting', directory: '/test/Metadata', startedAt: null, closedAt: null, interrupted: null,
  mode: 'normal', pending: false, resourcePending: true, items: [resourcePending],
}
const healthyReport: MetadataStatus = {
  ...waitingReport, reportId: 'healthy', resourcePending: false,
  items: [{ ...resourcePending, state: 'consistent', reason: null }],
}
const faultyReport: MetadataStatus = {
  ...waitingReport, reportId: 'faulty', mode: 'recovery', resourcePending: false,
  items: [{ ...resourcePending, state: 'unavailable', reason: '交付清单摘要不匹配' }],
}

// 活动组件只有待收尾状态，不能因为同样挂起而误走资源重查。
const runtime: MetadataItem = {
  id: 'runtime', kind: 'installed-component', key: 'proton:demo', state: 'runtime-pending', fields: [], generation: 1, actions: ['restore'],
}

// 定时器推进真实组件的复查逻辑，不手动写入报告或主动点击第二次校验。
test('手工校验碰到资源锁只展示待复查，释放后更新为一致', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost({ ...healthyReport, items: [runtime] })
  metadata.check.mockResolvedValueOnce({ value: waitingReport }).mockResolvedValue({ value: healthyReport })
  const { root, pinia } = await mountRecovery(metadata)
  // 其他运行等待沿用原来的关注状态，且不唤起资源后台校验。
  await vi.advanceTimersByTimeAsync(2000)
  expect(root.textContent).toContain('有未结运行操作')
  expect(metadata.check).not.toHaveBeenCalled()

  control(root, 'check').click()
  await vi.advanceTimersByTimeAsync(0)
  const waiting = row(root, 'resource-manifests')
  expect(waiting.textContent).toContain('资源忙，稍后复查。')
  expect(waiting.querySelector('fieldset')).toBeNull()
  expect(root.textContent).not.toMatch(/全部一致|项需关注|差异字段/)
  // 汇总、大类、子类必须独立统计等待，不能只替换行内提示。
  for (const selector of ['.section-head__title', '.recovery-group__meta', '.kind-cluster__meta']) {
    expect(root.querySelector(selector)?.textContent).toContain('1 项待复查')
  }

  // 同一份等待报告切换语言，不能直接泄露语义键或残留中文文案。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(waiting.textContent).toContain('Resources are busy.')
  expect(root.textContent).toContain('1 awaiting recheck')
  await vi.advanceTimersByTimeAsync(4000)
  expect(root.textContent).toContain('All consistent')
  expect(root.textContent).not.toContain('awaiting recheck')
  expect(document.querySelector('.el-notification.app-feedback')).toBeNull()
  expect(metadata.check).toHaveBeenCalledTimes(2)
})

test('后台资源复查不能被手工取消控件停止', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost(waitingReport)
  const check = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  // 悬挂的后台请求仍在运行；隐藏取消入口不能靠等它自然结束来实现。
  metadata.check.mockReturnValueOnce(check.promise)
  const { root } = await mountRecovery(metadata)
  await vi.advanceTimersByTimeAsync(1000)
  // 自动复查不带手工令牌，因此即使按钮忙碌也没有可取消的检查。
  expect(metadata.check).toHaveBeenCalledExactlyOnceWith()
  expect(control(root, 'check').disabled).toBe(true)
  expect(control(root, 'cancel-check')).toBeNull()
  check.resolve({ value: healthyReport })
  await vi.advanceTimersByTimeAsync(0)
  expect(root.textContent).toContain('全部一致')
  expect(metadata.cancelCheck).not.toHaveBeenCalled()
})

test('临时档案提示与资源锁同时出现，复查释放等待并保留档案警告', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const session = { profileIssue: 'dataRecovery.reason.profileInUse' }
  const metadata = recoveryHost(withStartupNotices(waitingReport, session))
  metadata.check.mockResolvedValueOnce({ value: withStartupNotices(waitingReport, session) })
    .mockResolvedValue({ value: withStartupNotices(healthyReport, session) })
  // 临时档案不能读取 Chromium 原件，直接使用宿主的复查许可。
  const { root, router } = await mountSurface(App, { path: '/about', globals: {
    ssmt4Desktop: { metadata, recovery: true, startupIssue: true },
  } })
  await vi.advanceTimersByTimeAsync(1000)
  expect(metadata.check).toHaveBeenCalledExactlyOnceWith()
  await router.push({ name: 'settings', query: { section: 'data-recovery' } })
  await vi.advanceTimersByTimeAsync(0)
  expect(root.textContent).toContain('资源忙，稍后复查。')
  expect(root.textContent).toContain('另一个启动器窗口正在使用个人档案')
  // 进入设置页后仍共用同一个计时器，终态只清除资源等待。
  await vi.advanceTimersByTimeAsync(5000)
  expect(metadata.check).toHaveBeenCalledTimes(2)
  expect(root.textContent).not.toContain('资源忙，稍后复查。')
  expect(root.textContent).toContain('另一个启动器窗口正在使用个人档案')
  expect(row(root, 'metadata').querySelector('fieldset')).toBeNull()
})

test('普通窗口保留启动提示时也能按首次观测回执复查资源', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost(waitingReport)
  const request = vi.fn().mockResolvedValue({ mode: 'normal', resourcePending: true })
  // 启动原因不属于业务报告，解除资源锁后启动警告仍然存在。
  metadata.check.mockResolvedValue({ value: withStartupNotices(healthyReport, { reason: '启动提示' }) })
  await mountSurface(App, { path: '/about', globals: {
    ssmt4Desktop: { metadata, startupIssue: true }, ssmt4BrowserStorage: { request, onClose: vi.fn() }, indexedDB: new IDBFactory(),
  } })
  await vi.advanceTimersByTimeAsync(2000)
  expect(metadata.check).toHaveBeenCalledExactlyOnceWith()
  expect(notice('部分数据需要处理')).toBeDefined()
})

test('浏览器来源不计入资源等待；资源锁释放后不会自动复查浏览器', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost({ ...waitingReport, items: [resourcePending, unobservedBrowser] })
  metadata.check.mockResolvedValue({ value: { ...healthyReport, items: [...healthyReport.items, unobservedBrowser] } })
  const { root } = await mountRecovery(metadata)
  await vi.advanceTimersByTimeAsync(0)
  expect(root.querySelector('#metadata-browser-sources')).not.toBeNull()
  // 概览汇总两种等待；资源分组只统计可后台复查的交付项。
  expect(root.querySelector('.health-panel')?.textContent).toMatch(/待关注\s*0\s*2 项待复查/)
  expect(root.querySelector('.section-head__title')?.textContent).toContain('1 项待复查')

  await vi.advanceTimersByTimeAsync(1000)
  expect(metadata.check).toHaveBeenCalledExactlyOnceWith()
  expect(root.querySelector('.section-head__title')?.textContent).not.toContain('项待复查')
  expect(root.querySelector('#metadata-browser-sources')).not.toBeNull()
  // 保留浏览器提示不等于保留资源轮询，继续推进定时器验证两者独立。
  await vi.advanceTimersByTimeAsync(4000)
  expect(metadata.check).toHaveBeenCalledOnce()
})

// 真实故障保留项目级原因，通信故障则保留诊断号并停止自动校验。
test.each([
  { label: '真实资源故障', reply: { value: faultyReport }, text: '交付清单摘要不匹配', warning: '部分数据需要处理' },
  { label: 'IPC 故障', reply: { error: '不可用', operationId: 'metadata-offline' }, text: '诊断 metadata-offline', warning: undefined },
])('普通启动遇到资源锁保持安静，复查遇到$label后停止', async ({ reply, text, warning }) => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const metadata = recoveryHost(waitingReport)
  metadata.check.mockResolvedValueOnce({ value: waitingReport }).mockResolvedValue(reply)
  const request = vi.fn().mockResolvedValue({ mode: 'normal', resourcePending: true })
  const { root, router } = await mountSurface(App, { path: '/about', globals: {
    ssmt4Desktop: { metadata }, ssmt4BrowserStorage: { request, onClose: vi.fn() }, indexedDB: new IDBFactory(),
  } })
  // 未打开设置页就开始重查；打开后共享同一个计时器和校验回执。
  await vi.advanceTimersByTimeAsync(1000)
  expect(metadata.check).toHaveBeenCalledOnce()
  expect(notice('部分数据需要处理')).toBeUndefined()
  await router.push({ name: 'settings', query: { section: 'data-recovery' } })
  await vi.advanceTimersByTimeAsync(0)
  expect(root.textContent).toContain('资源忙，稍后复查。')

  // 保持页面打开，证明终态不积累重复的提醒或校验。
  await vi.advanceTimersByTimeAsync(5000)
  if (warning) {
    expect(root.textContent).toContain(text)
    expect(root.textContent).not.toContain('项待复查')
    expect(notice(warning)).toBeUndefined()
  } else {
    expect(notice(text)).toBeDefined()
    expect(notice('部分数据需要处理')).toBeUndefined()
  }
  expect(document.querySelectorAll('.el-notification.app-feedback')).toHaveLength(warning ? 0 : 1)
  expect(metadata.check).toHaveBeenCalledTimes(2)
  expect(request.mock.calls.map(([phase]) => phase)).toEqual(['start'])
})

test('设置页有待确认选择时不以后台复查替换报告', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  // 未认可的工作区不阻断启动，仍可在资源等待时独立选择。
  const workspace: MetadataItem = {
    id: 'workspace', kind: 'config-home-games', key: 'global', state: 'added', fields: [], generation: 0, actions: ['accept'],
  }
  const metadata = recoveryHost({ ...waitingReport, items: [resourcePending, workspace] })
  metadata.check.mockResolvedValue({ value: healthyReport })
  const { root } = await mountRecovery(metadata)
  await vi.advanceTimersByTimeAsync(0)
  option(row(root, workspace.kind), 'accept').click()
  await nextTick()
  control(root, 'plan').click()
  await vi.advanceTimersByTimeAsync(4000)
  expect(root.querySelector('#metadata-confirmation[open]')).not.toBeNull()
  expect(option(row(root, workspace.kind), 'accept').checked).toBe(true)
  expect(metadata.check).not.toHaveBeenCalled()

  // 撤销确认和选择才释放报告；此后无需再次点校验。
  root.querySelector('#metadata-confirmation[open]')!.dispatchEvent(new Event('cancel', { cancelable: true }))
  option(row(root, workspace.kind), 'skip').click()
  await vi.advanceTimersByTimeAsync(2000)
  expect(metadata.check).toHaveBeenCalledOnce()
  expect(root.textContent).toContain('全部一致')
})
