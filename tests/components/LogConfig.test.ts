import { createPinia, disposePinia } from 'pinia'
import { afterEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, nextTick, onMounted, ref } from 'vue'
import { translate } from '../../locales/translate.mjs'
import LogConfig from '../../src/components/settings/diagnostics/LogConfig.vue'
import { useFeedbackNotice } from '../../src/composables/useFeedbackNotice'
import { useLogViewer } from '../../src/composables/useLogViewer'
import type { StorageSnapshot } from '../../src/desktop'
import { showNotification } from '../../src/feedback'
import type { LogStoragePolicy } from '../../src/shared/log-storage'

// 只截取提示出口；测试挂载实际表单与 composable，跨进程回执由桌面桥夹具产生。
vi.mock('../../src/feedback', () => ({ showMessage: vi.fn(), showNotification: vi.fn(() => ({ close: vi.fn() })) }))
afterEach(() => vi.unstubAllGlobals())

const savedPolicy: LogStoragePolicy = {
  // 从合法的不轮转策略开始，打开压缩后才触发字段间约束。
  enabled: true, compress: false, maxFileMiB: 0, maxFileAgeSeconds: 90,
  maxSessionMiB: 0, maxTotalMiB: 2048, maxFiles: 12, maxDays: 1,
}

type StorageBridge = NonNullable<Window['ssmt4Desktop']>['storage']

function mountSettings(storage?: StorageBridge) {
  const pending = Promise.withResolvers<null>()
  const storagePolicy = vi.fn().mockResolvedValue(savedPolicy)
  // 写者可以拒绝保存，也可以返回与发出的草稿不同的权威快照。
  const setStoragePolicy = vi.fn().mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ ...savedPolicy, compress: true, maxFileMiB: 32 })
  vi.stubGlobal('ssmt4Diagnostics', storage ? { storagePolicy, setStoragePolicy } : undefined)
  vi.stubGlobal('ssmt4Desktop', storage ? { storage } : undefined)
  vi.stubGlobal('useUiText', () => (key: string, params?: Record<string, string | number>) => translate('zh-CN', key, params))
  for (const [name, value] of Object.entries({ computed, onMounted, ref, useFeedbackNotice, useLogViewer })) vi.stubGlobal(name, value)
  // 挂到文档上，使用真实复选框点击行为，而不是直接写入 Vue 草稿。
  const root = document.body.appendChild(document.createElement('div'))
  const pinia = createPinia()
  const app = createApp(LogConfig).use(pinia)
  app.mount(root)
  onTestFinished(() => { app.unmount(); disposePinia(pinia); root.remove() })
  return { root, pending, setStoragePolicy }
}

test('压缩需要单文件上限；保存失败保留草稿，重试后显示写者快照', async () => {
  // 日志目录不跟随自定义的数据和配置目录。
  const active = { data: '/mnt/custom/data', config: '/mnt/custom/config', logs: '/workspace/.SSMT4-Linux/logs' }
  const state: StorageSnapshot = {
    active, next: active, overrides: { data: active.data, config: active.config }, pending: false, error: null,
  }
  const storage = vi.fn<StorageBridge>().mockResolvedValue({ state })
  const { root, pending, setStoragePolicy } = mountSettings(storage)
  const form = await vi.waitFor(() => {
    const form = root.querySelector('form')
    expect(form).not.toBeNull()
    return form!
  })
  await vi.waitFor(() => expect(root.querySelector('.log-directory__path bdi')?.textContent).toBe(active.logs))
  expect(storage).toHaveBeenCalledExactlyOnceWith('read')
  const compress = form.querySelector<HTMLInputElement>('[name="compress"]')!
  const size = form.querySelector<HTMLInputElement>('[name="maxFileMiB"]')!
  const save = form.querySelector<HTMLButtonElement>('[type="submit"]')!
  // 汇总和轮转预览分别使用 GiB 和秒，不能把原始整数当成相同单位。
  expect(root.textContent).toContain('2.0 GiB')
  expect(root.textContent).toContain('90 秒')
  expect(save.disabled).toBe(false)

  // 模拟表单直接收到提交动作，验证禁用按钮之外也不会把非法策略发到宿主。
  compress.click()
  await nextTick()
  expect(compress.getAttribute('aria-invalid')).toBe('true')
  expect(save.disabled).toBe(true)
  form.dispatchEvent(new Event('submit', { cancelable: true }))
  expect(setStoragePolicy).not.toHaveBeenCalled()

  size.value = '16'
  size.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  expect(save.disabled).toBe(false)
  save.click()
  await nextTick()
  // 写者尚未回复时锁住同一份草稿，避免重复持久化。
  expect(save.disabled).toBe(true)
  expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...savedPolicy, compress: true, maxFileMiB: 16 })

  // 传输返回空表示拒绝；编辑值必须仍在表单里，才能在原地重试。
  pending.resolve(null)
  await vi.waitFor(() => expect(save.disabled).toBe(false))
  expect(size.value).toBe('16')
  expect(compress.checked).toBe(true)
  expect(showNotification).toHaveBeenCalledWith('error', '日志存储', '无法保存日志存储设置。输入已保留，请重试。')
  save.click()
  // 成功后的输入显示写者保存的 32 MiB 而不是本次提交的 16 MiB。
  await vi.waitFor(() => expect(size.value).toBe('32'))
})

test('浏览器预览不展示本机日志目录或桌面查看入口', async () => {
  const { root } = mountSettings()
  expect(root.querySelector('.log-directory')).toBeNull()
  expect(root.querySelector('#open-log-viewer')).toBeNull()
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('info', '日志存储',
    expect.objectContaining({ text: '此功能需要桌面诊断服务。', persistent: true })))
})
