import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import LogConfig from '@/components/settings/diagnostics/LogConfig.vue'
import { mountSurface } from '../support/mount'
import type { IpcFailure, StorageSnapshot } from '@/desktop/bridge'
import type { LogStoragePolicy } from '@/shared/diagnostics/logStorage'
import { failure, notice, t } from './fixtures'

const savedPolicy: LogStoragePolicy = {
  // 从合法的不轮转策略开始，打开压缩后才触发字段间约束。
  enabled: true, compress: false, rawGameCapture: false, maxFileMiB: 0, maxFileAgeSeconds: 90,
  maxSessionMiB: 0, maxTotalMiB: 2048, maxFiles: 12, maxDays: 1,
}

const formSnapshot = {
  policy: savedPolicy,
  // 故意让单文件上限和默认发布版本不同，验证表单只用宿主交付的限制。
  limits: { maxFileMiB: 37, maxFileAgeSeconds: 3600, maxSessionMiB: 1024, maxFiles: 128, maxTotalMiB: 4096, maxDays: 30 },
  minCompressedFileMiB: 1,
}

type StorageBridge = NonNullable<Window['ssmt4Desktop']>['storage']

// 日志目录不跟随自定义的数据和配置目录。
const active = { data: '/mnt/custom/data', config: '/mnt/custom/config', logs: '/workspace/.SSMT4-Linux/logs' }
const state: StorageSnapshot = {
  active, next: active, overrides: { data: active.data, config: active.config }, pending: false, error: null,
}

async function mountSettings(storage?: StorageBridge) {
  const pending = Promise.withResolvers<IpcFailure | null>()
  const storagePolicy = vi.fn().mockResolvedValue(formSnapshot)
  // 写者可以拒绝保存，也可以返回与发出的草稿不同的权威快照。
  const setStoragePolicy = vi.fn().mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ ...savedPolicy, compress: true, rawGameCapture: true, maxFileMiB: 32 })
  const write = vi.fn<NonNullable<Window['ssmt4Logging']>['write']>().mockResolvedValue(undefined)
  const { root } = await mountSurface(LogConfig, { globals: {
    ssmt4Diagnostics: storage ? { storagePolicy, setStoragePolicy } : undefined,
    ssmt4Desktop: storage ? { storage } : undefined,
    ssmt4Logging: storage ? { write } : undefined,
  } })
  return { root, pending, setStoragePolicy, storagePolicy, write }
}

test('压缩需要单文件上限；保存失败保留草稿，重试后显示写者快照', async () => {
  const storage = vi.fn<StorageBridge>().mockResolvedValue({ state })
  const { root, pending, storagePolicy, setStoragePolicy, write } = await mountSettings(storage)
  const form = await vi.waitFor(() => {
    const form = root.querySelector('form')
    expect(form).not.toBeNull()
    return form!
  })
  await vi.waitFor(() => expect(root.querySelector('.log-directory__path bdi')?.textContent).toBe(active.logs))
  expect(storage).toHaveBeenCalledExactlyOnceWith('read')
  expect(storagePolicy).toHaveBeenCalledExactlyOnceWith('form')
  const compress = form.querySelector<HTMLInputElement>('[name="compress"]')!
  const raw = form.querySelector<HTMLInputElement>('[name="rawGameCapture"]')!
  const size = form.querySelector<HTMLInputElement>('[name="maxFileMiB"]')!
  const save = form.querySelector<HTMLButtonElement>('[type="submit"]')!
  // 汇总和轮转预览分别使用 GiB 和秒，不能把原始整数当成相同单位。
  expect(root.textContent).toContain('2.0 GiB')
  expect(root.textContent).toContain('90 秒')
  expect(save.disabled).toBe(false)
  expect(write).not.toHaveBeenCalled()

  // 模拟表单直接收到提交动作，验证禁用按钮之外也不会把非法策略发到宿主。
  compress.click()
  await nextTick()
  expect(compress.getAttribute('aria-invalid')).toBe('true')
  expect(save.disabled).toBe(true)
  form.dispatchEvent(new Event('submit', { cancelable: true }))
  expect(setStoragePolicy).not.toHaveBeenCalled()
  // 页面拒绝和写者拒绝是两个独立故障，不能只有后者留下证据。
  await vi.waitFor(() => expect(write).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    level: 'ERROR', module: 'ui', event: 'settings.logs.compressionRequiresSize',
    message: '启用压缩前，请设置大于 0 的单文件轮转大小。',
  })))

  expect(size.max).toBe('37')
  size.value = '38'
  size.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  expect(size.getAttribute('aria-invalid')).toBe('true')
  expect(save.disabled).toBe(true)
  size.value = '16'
  size.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  // 开启原始捕获与轮转设置共用保存动作，切换草稿本身不能创建持久设置。
  expect(raw.checked).toBe(false)
  raw.click()
  await nextTick()
  expect(save.disabled).toBe(false)
  save.click()
  await nextTick()
  // 写者尚未回复时锁住同一份草稿，避免重复持久化。
  expect(save.disabled).toBe(true)
  expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...savedPolicy, compress: true, rawGameCapture: true, maxFileMiB: 16 })
  expect(write).toHaveBeenCalledTimes(1)

  // 传输返回空表示拒绝；编辑值必须仍在表单里，才能在原地重试。
  pending.resolve(null)
  await vi.waitFor(() => expect(save.disabled).toBe(false))
  expect(size.value).toBe('16')
  expect(compress.checked).toBe(true)
  expect(raw.checked).toBe(true)
  expect(write).toHaveBeenLastCalledWith(expect.objectContaining({
    level: 'ERROR', event: 'settings.logs.saveFailed', message: '无法保存日志存储设置。输入已保留，请重试。',
  }))
  save.click()
  // 成功后的输入显示写者保存的 32 MiB 而不是本次提交的 16 MiB。
  await vi.waitFor(() => expect(size.value).toBe('32'))
  expect(write).toHaveBeenCalledTimes(3)
  expect(write).toHaveBeenLastCalledWith(expect.objectContaining({
    level: 'INFO', module: 'ui', event: 'settings.logs.saved', message: '日志设置已保存。',
  }))
})

test.each([
  { code: 'CONFIG_PUBLISHED_UNSYNCED', key: 'configSave.unsynced', sizeAfter: '23', reads: 2 },
  { code: 'CONFIG_READ_ONLY', key: 'configSave.readOnly', sizeAfter: '16', reads: 1 },
])('日志设置收到 $code 后区分已写入和保留草稿，不显示保存成功', async ({ code, key, sizeAfter, reads }) => {
  const { root, pending, storagePolicy, setStoragePolicy } = await mountSettings(vi.fn<StorageBridge>().mockResolvedValue({ state }))
  const save = await vi.waitFor(() => {
    const control = root.querySelector<HTMLButtonElement>('#log-storage-save')
    expect(control).not.toBeNull()
    return control!
  })
  const size = root.querySelector<HTMLInputElement>('[name="maxFileMiB"]')!
  size.value = '16'
  size.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  const problem = failure('native save failure')
  // 让复读与本次草稿不同，才能区分「已发布」和仅保留未提交的编辑。
  storagePolicy.mockResolvedValueOnce({ ...savedPolicy, maxFileMiB: 23 })
  save.click()
  pending.resolve({ ...problem, errorCode: code })
  await notice(`${t(key)} [诊断 ${problem.operationId}]`)
  expect(size.value).toBe(sizeAfter)
  expect(document.querySelector('.el-message.app-feedback')?.textContent ?? '').not.toContain(t('settings.logs.saved'))
  expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...savedPolicy, maxFileMiB: 16 })
  // 只读拒绝没有发布可复核；复读会丢失用户原本可在恢复可写后重试的草稿。
  expect(storagePolicy).toHaveBeenCalledTimes(reads)
})

test('旧版日志桥仅返回策略时仍可编辑，页面不猜测写者的配额', async () => {
  const storagePolicy = vi.fn().mockResolvedValue(savedPolicy)
  const setStoragePolicy = vi.fn().mockResolvedValue({ ...savedPolicy, maxFileMiB: 1 })
  const { root } = await mountSurface(LogConfig, { globals: { ssmt4Diagnostics: { storagePolicy, setStoragePolicy } } })
  const size = await vi.waitFor(() => {
    const input = root.querySelector<HTMLInputElement>('[name="maxFileMiB"]')
    expect(input).not.toBeNull()
    return input!
  })
  // 范围提示不存在时，读屏器也不应引用未挂载的元素。
  expect(size.max).toBe('')
  expect(size.hasAttribute('aria-describedby')).toBe(false)
  // 只有设置项自身可以回传，旧写者也不会收到它无法识别的元数据。
  size.value = '1'
  size.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  root.querySelector<HTMLButtonElement>('#log-storage-save')!.click()
  await vi.waitFor(() => expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...savedPolicy, maxFileMiB: 1 }))
})

test('浏览器预览不展示本机日志目录或桌面查看入口', async () => {
  const { root, write } = await mountSettings()
  expect(root.querySelector('.log-directory')).toBeNull()
  expect(root.querySelector('#open-log-viewer')).toBeNull()
  await vi.waitFor(() => expect(document.querySelector('.el-notification.app-feedback')?.textContent)
    .toContain('此功能需要桌面诊断服务。'))
  expect(write).not.toHaveBeenCalled()
})
