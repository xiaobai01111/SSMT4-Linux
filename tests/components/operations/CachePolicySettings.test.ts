import { createPinia, disposePinia } from 'pinia'
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, h, nextTick, onMounted, ref, shallowRef } from 'vue'
import type { CacheBridge, CachePolicySnapshot } from '@/features/storage/cache'
import CachePolicySettings from '@/components/settings/maintenance/cache/CachePolicySettings.vue'
import { useFeedbackNotice } from '@/composables/useFeedbackNotice'
import { useUiText } from '@/composables/useUiText'
import { showNotification } from '@/features/feedback/notifications'

// 保留表单、翻译和通知调度，只隔离 Electron 回执和通知呈现层。
vi.mock('@/features/feedback/notifications', () => ({ showNotification: vi.fn(() => ({ close: vi.fn() })) }))
beforeEach(() => {
  vi.clearAllMocks()
  // Vitest 不安装 Nuxt 插件，直接提供真实的自动导入实现。
  for (const [key, value] of Object.entries({ computed, onMounted, ref, shallowRef, useFeedbackNotice, useUiText })) {
    vi.stubGlobal(key, value)
  }
})
afterEach(() => vi.unstubAllGlobals())

// 尚未编辑时磁盘与启动策略一致，表单不应提示需要保存或重启。
const active = { enabled: true, limitGiB: 8, retentionDays: 30, onStartup: false }
const initial = { active, activeIssue: null, saved: active }

function desktopPolicy(snapshot: CachePolicySnapshot = initial) {
  return {
    policy: vi.fn<CacheBridge['policy']>().mockResolvedValue({ value: snapshot }),
    savePolicy: vi.fn<CacheBridge['savePolicy']>(),
  }
}

function mountPolicy(bridge: ReturnType<typeof desktopPolicy>) {
  const root = document.body.appendChild(document.createElement('div'))
  const pinia = createPinia()
  // 该表单只消费缓存桥的两个策略方法，不为无关的清理操作构造替身。
  const app = createApp(() => h(CachePolicySettings, { bridge: bridge as CacheBridge })).use(pinia)
  app.mount(root)
  onTestFinished(() => { app.unmount(); disposePinia(pinia); root.remove() })
  return root
}

async function policyControls(root: HTMLElement) {
  await vi.waitFor(() => expect(root.querySelector('button[type="submit"]')).not.toBeNull())
  return { save: root.querySelector<HTMLButtonElement>('button[type="submit"]')!,
    limit: root.querySelector<HTMLInputElement>('#cache-policy-limitGiB')!,
    retention: root.querySelector<HTMLInputElement>('#cache-policy-retentionDays')! }
}

async function enter(input: HTMLInputElement, value: string) {
  // 与文本编辑一样发送 input，不能直接替换组件的草稿状态。
  input.value = value
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
}

test.each(['1e3', '4294967296'])('限额 %s 不符合整数契约，修正前无法提交', async invalid => {
  const bridge = desktopPolicy()
  const { limit, save } = await policyControls(mountPolicy(bridge))
  expect(save.disabled).toBe(true)
  await enter(limit, invalid)
  expect(limit.getAttribute('aria-invalid')).toBe('true')
  expect(limit.getAttribute('aria-describedby')).toContain('cache-policy-validation')
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('error', '自动清理',
    expect.objectContaining({ id: 'cache-policy-validation', text: '请输入 0 至 4294967295 的整数。' })))
  expect(save.disabled).toBe(true)
  // 表单使用 novalidate，必须由组件拒绝此类提交，而不是依赖原生数值校验。
  save.form!.requestSubmit()
  expect(bridge.savePolicy).not.toHaveBeenCalled()

  // 上限是闭区间，修正为最大合法值应立即恢复提交资格。
  await enter(limit, '4294967295')
  expect(limit.getAttribute('aria-invalid')).toBe('false')
  expect(limit.getAttribute('aria-describedby')).not.toContain('cache-policy-validation')
  expect(save.disabled).toBe(false)
})

test('保存失败保留草稿，重试后展示宿主实际保存的策略', async () => {
  const bridge = desktopPolicy(), pending = Promise.withResolvers<Awaited<ReturnType<CacheBridge['savePolicy']>>>()
  // 零天是显式设置，不能按缺省值丢弃。
  const requested = { ...active, limitGiB: 20, retentionDays: 0 }
  bridge.savePolicy.mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ value: { ...initial, saved: { ...requested, limitGiB: 16 } } })
  const { limit, retention, save } = await policyControls(mountPolicy(bridge))
  await enter(limit, '20')
  await enter(retention, '0')
  save.click()
  await nextTick()
  expect(save.textContent?.trim()).toBe('正在保存…')
  expect(save.disabled).toBe(true)
  expect(limit.disabled).toBe(true)
  // 宿主尚未回执时再次提交不能覆盖原请求或提前解锁表单。
  save.form!.requestSubmit()
  expect(bridge.savePolicy).toHaveBeenCalledExactlyOnceWith(requested)

  // 主进程拒绝写入时返回诊断号，失败草稿尚未影响启动策略。
  pending.resolve({ error: '配置文件不可写', operationId: '1-2-4', errorCode: 'CONFIG_READ_ONLY' })
  await vi.waitFor(() => expect(save.disabled).toBe(false))
  expect(showNotification).toHaveBeenCalledWith('error', '自动清理', '启动器的配置存储以只读方式挂载，未保存本次更改。请恢复写入后重试。 [诊断 1-2-4]')
  expect(showNotification).not.toHaveBeenCalledWith('warning', '需重启', expect.anything())
  expect(bridge.policy).toHaveBeenCalledOnce()
  expect([limit.value, retention.value]).toEqual(['20', '0'])
  save.click()
  // 已保存快照由宿主决定。当前运行仍按旧值工作，此时才提示下次启动生效。
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('warning', '需重启',
    expect.objectContaining({ text: '已保存的自动清理策略将在下次启动时生效。' })))
  expect(bridge.savePolicy).toHaveBeenNthCalledWith(2, requested)
  expect([limit.value, retention.value]).toEqual(['16', '0'])
  expect(save.disabled).toBe(true)
})

test('缓存策略已写入但未能同步时重新读取已保存值', async () => {
  const bridge = desktopPolicy()
  bridge.policy.mockResolvedValueOnce({ value: initial })
    .mockResolvedValueOnce({ value: { ...initial, saved: { ...active, limitGiB: 16 } } })
  bridge.savePolicy.mockResolvedValue({ error: 'native sync failure', errorCode: 'CONFIG_PUBLISHED_UNSYNCED', operationId: '1-2-4' })
  const { limit, save } = await policyControls(mountPolicy(bridge))
  await enter(limit, '20')
  save.click()
  // 读回的是已保存策略，并非此次填写值；运行态仍从独立的活动策略读取。
  await vi.waitFor(() => expect(limit.value).toBe('16'))
  expect(showNotification).toHaveBeenCalledWith('warning', '自动清理', expect.stringContaining('请查看当前设置，不要重复保存。 [诊断 1-2-4]'))
  expect(save.disabled).toBe(true)
  expect(bridge.policy).toHaveBeenCalledTimes(2)
  expect(bridge.savePolicy).toHaveBeenCalledOnce()
})

test('损坏配置载入宿主默认草稿，不必改字段即可提交修复', async () => {
  const bridge = desktopPolicy(), reading = Promise.withResolvers<Awaited<ReturnType<CacheBridge['policy']>>>()
  bridge.policy.mockReturnValueOnce(reading.promise)
  bridge.savePolicy.mockResolvedValueOnce({ value: initial })
  const root = mountPolicy(bridge)
  await nextTick()
  expect(root.querySelector('[role="status"]')?.textContent).toContain('正在读取…')
  expect(root.querySelector('button[type="submit"]')).toBeNull()

  // 默认值是可提交草稿而非已保存配置，读取坏字段不能把保存按钮锁死。
  const issue = '缓存上限字段损坏 [诊断 1-2-5]'
  reading.resolve({ value: { saved: null, savedIssue: issue, active: null, activeIssue: issue, defaults: active } })
  const { save, limit } = await policyControls(root)
  expect(showNotification).toHaveBeenCalledWith('error', '自动清理',
    expect.objectContaining({ text: `${issue}\n已载入默认草稿，可编辑并保存以修复配置。\n本次启动未加载自动清理策略。` }))
  expect(limit.value).toBe('8')
  expect(save.disabled).toBe(false)
  save.click()
  expect(bridge.savePolicy).toHaveBeenCalledExactlyOnceWith(active)
  await vi.waitFor(() => expect(save.disabled).toBe(true))
})
