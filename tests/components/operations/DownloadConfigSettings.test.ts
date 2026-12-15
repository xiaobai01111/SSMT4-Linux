import { ElMessage, ElNotification } from 'element-plus'
import { createPinia, disposePinia } from 'pinia'
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, nextTick, onMounted, ref, useId } from 'vue'
import schema from '../../../src/shared/limits.ts'
import { translate } from '../../../src/shared/translate.ts'
import DownloadConfigSettings from '@/components/downloads/DownloadConfigSettings.vue'
import { useFeedbackNotice } from '@/composables/useFeedbackNotice'
import { useUiText } from '@/composables/useUiText'
import type { DownloadLimits } from '@/desktop/bridge'

type DownloadConfig = NonNullable<Window['ssmt4Desktop']>['downloadConfig']
const { activeTasks, connections, perFile, networkTimeoutSeconds: timeout } = schema.ranges
const snapshot: DownloadLimits = {
  activeTasks: activeTasks.default, connections: connections.default, perFile: perFile.default, globalBytesPerSecond: '1048576',
  proxy: 'system', networkTimeoutSeconds: timeout.default === timeout.max ? timeout.min : timeout.max,
}
const t = (key: string) => translate('zh-CN', key)

beforeEach(() => {
  // 独立挂载没有 Nuxt 自动导入；补齐真实实现，保留通知的重试按钮和生命周期。
  for (const [name, implementation] of Object.entries({ computed, onMounted, ref, useFeedbackNotice, useId, useUiText })) {
    vi.stubGlobal(name, implementation)
  }
})
afterEach(() => vi.unstubAllGlobals())

function mountSettings(config?: DownloadConfig) {
  // 无桌面桥才是浏览器预览，不能用空回执来替代缺少桥的场景。
  vi.stubGlobal('ssmt4Desktop', config && { downloadConfig: config })
  // 挂到文档中，让浏览器的提交按钮行为与通知挂载位置都与页面一致。
  const root = document.body.appendChild(document.createElement('div'))
  const pinia = createPinia()
  const app = createApp(DownloadConfigSettings).use(pinia)
  onTestFinished(async () => {
    app.unmount()
    document.body.removeChild(root)
    disposePinia(pinia)
    // 通知挂在表单之外；等退场结束，避免上一用例的重试按钮被下一用例点到。
    ElNotification.closeAll()
    ElMessage.closeAll()
    await vi.waitFor(() => expect(document.querySelector('[role="alert"]')).toBeNull())
  })
  app.mount(root)
  return { root, form: () => root.querySelector('form'), input: (name: string) => root.querySelector<HTMLInputElement>(`input[name="${name}"]`)! }
}

async function enter(input: HTMLInputElement, value: string) {
  // DOM 赋值不会触发输入事件；草稿必须经由真实表单更新。
  input.value = value
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
}

test('浏览器预览只提示在桌面打开，不生成配置表单', async () => {
  const { form } = mountSettings()
  await vi.waitFor(() => expect(document.querySelector('[role="alert"]')?.textContent).toContain(t('download.config.desktopOnly')))
  expect(form()).toBeNull()
})

test('读取失败后可从通知重试，宿主回执到达前不生成默认表单', async () => {
  // 首次与重试各持有独立回执，加载断言不依赖 Vue 刷新与微任务的先后。
  const initial = Promise.withResolvers<null>(), pending = Promise.withResolvers<DownloadLimits>()
  const read = vi.fn<DownloadConfig['read']>().mockReturnValueOnce(initial.promise).mockReturnValueOnce(pending.promise)
  const { root, form, input } = mountSettings({ read, save: vi.fn() })
  await nextTick()
  expect(root.querySelector('[role="status"]')?.textContent).toBe(t('download.action.loading'))
  initial.resolve(null)
  const retry = await vi.waitFor(() => {
    const alert = document.querySelector('[role="alert"]')
    expect(alert?.textContent).toContain(t('download.config.readFailed'))
    return alert!.querySelector('button')!
  })
  expect(form()).toBeNull()
  expect(retry.textContent).toBe(t('download.action.retry'))
  retry.click()
  await nextTick()
  // 故意延迟回执，验证重试期间没有可重复点击的入口，也没有伪造的初始值。
  expect(retry.disabled).toBe(true)
  expect(form()).toBeNull()
  expect(read).toHaveBeenCalledTimes(2)
  pending.resolve(snapshot)
  // 宿主的非默认超时能区分真正读回配置与仅解除加载。
  await vi.waitFor(() => expect(input('networkTimeoutSeconds')?.value).toBe(String(snapshot.networkTimeoutSeconds)))
  // 限速字段显示 MiB/s，不能把宿主的字节数字串直接放入输入框。
  expect(input('rate').value).toBe('1')
  await vi.waitFor(() => expect(document.querySelector('[role="alert"]')).toBeNull())
})

test('无效限速在表单提交入口被拒绝，不写入宿主', async () => {
  const save = vi.fn<DownloadConfig['save']>()
  const { root, form, input } = mountSettings({ read: async () => snapshot, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const rate = input('rate')
  // 科学记数法可表示数值，却不在此字段的十进制输入协议内。
  await enter(rate, '1e2')
  expect(root.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(true)
  expect(rate.getAttribute('aria-invalid')).toBe('true')
  expect(rate.getAttribute('aria-describedby')?.split(' ')).toContain('download-error')
  await vi.waitFor(() => expect(document.getElementById('download-error')?.textContent).toBe(t('download.config.validation.rateFormat')))
  // 直接送交表单事件，确认不能仅凭禁用按钮来阻止回车等提交路径。
  form()!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }))
  expect(save).not.toHaveBeenCalled()

  await enter(rate, String(BigInt(schema.globalBytesPerSecond.max) + 1n))
  await vi.waitFor(() => {
    const text = document.getElementById('download-error')?.textContent
    expect(text).toContain(`${schema.globalBytesPerSecond.max} B/s`)
    expect(text).toContain('MiB/s')
    expect(text).not.toMatch(/\{\w+\}/)
  })
  form()!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }))
  expect(save).not.toHaveBeenCalled()
})

test('并发冲突由宿主回执标出，修改连接数后可重试', async () => {
  // 使用任意宿主文案，只有结构化原因才应标出并发输入项。
  const save = vi.fn<DownloadConfig['save']>().mockResolvedValueOnce({
    error: 'host refused', operationId: 'cafe-1-2', errorCode: 'DOWNLOAD_TASKS_EXCEED_CONNECTIONS',
  }).mockImplementationOnce(async value => value)
  const { form, input } = mountSettings({ read: async () => snapshot, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const submit = form()!.querySelector<HTMLButtonElement>('button[type="submit"]')!
  const count = input('activeTasks')
  const activeTasks = snapshot.connections + 1
  await enter(count, String(activeTasks))
  submit.click()
  expect(save).toHaveBeenCalledExactlyOnceWith({ ...snapshot, activeTasks })
  await vi.waitFor(() => expect(document.getElementById('download-error')?.textContent)
    .toBe(t('download.config.validation.activeTasksExceedConnections') + ' [诊断 cafe-1-2]'))
  expect(count.getAttribute('aria-invalid')).toBe('true')
  expect(count.value).toBe(String(activeTasks))
  expect(submit.disabled).toBe(true)
  // 修改关联项撤销旧提示，不能用失败回执覆盖尚未保存的草稿。
  await enter(input('connections'), String(activeTasks))
  expect(submit.disabled).toBe(false)
  submit.click()
  await vi.waitFor(() => expect(save).toHaveBeenLastCalledWith({ ...snapshot, activeTasks, connections: activeTasks }))
})

test.each(['zh-CN', 'en'])('网络超时越界时显示完整的 %s 范围提示且不提交', async (locale) => {
  const localized = (key: string, params?: Record<string, string | number>) => translate(locale, key, params)
  vi.stubGlobal('useUiText', () => localized)
  const save = vi.fn<DownloadConfig['save']>()
  const { root, form, input } = mountSettings({ read: async () => snapshot, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const seconds = input('networkTimeoutSeconds')
  expect(seconds.min).toBe(String(timeout.min))
  expect(seconds.max).toBe(String(timeout.max))
  const hint = root.querySelector('#download-networkTimeoutSeconds-hint')?.textContent
  expect(hint).toBe(localized('download.config.networkTimeoutHint', timeout))
  expect(hint).not.toMatch(/\{\w+\}/)

  await enter(seconds, String(timeout.max + 1))
  expect(seconds.getAttribute('aria-invalid')).toBe('true')
  await vi.waitFor(() => {
    const text = document.getElementById('download-error')?.textContent
    expect(text).toBe(localized('download.config.validation.networkTimeout', timeout))
    expect(text).not.toMatch(/\{\w+\}/)
  })
  form()!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }))
  expect(save).not.toHaveBeenCalled()
})

test.each([timeout.min, timeout.max])('超时端点 %i 秒可提交；保存失败保留草稿，重试后显示宿主快照', async (timeoutSeconds) => {
  const pending = Promise.withResolvers<{ error: string, operationId: string, errorCode: string }>()
  // 宿主快照可能含其他窗口已写入的字段，速率也不必等于本次请求。
  const saved = { ...snapshot, globalBytesPerSecond: '2097152', networkTimeoutSeconds: timeoutSeconds === timeout.max ? timeout.min : timeout.max }
  const save = vi.fn<DownloadConfig['save']>().mockReturnValueOnce(pending.promise).mockResolvedValueOnce(saved)
  const { root, form, input } = mountSettings({ read: async () => snapshot, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const submit = root.querySelector<HTMLButtonElement>('button[type="submit"]')!
  const rate = input('rate')
  await enter(rate, '1.25')
  await enter(input('networkTimeoutSeconds'), String(timeoutSeconds))
  submit.click()
  await nextTick()
  // 限速换算为字节数，但跨 IPC 仍须发送字符串而不是浮点数。
  const request = { ...snapshot, globalBytesPerSecond: '1310720', networkTimeoutSeconds: timeoutSeconds }
  expect(save).toHaveBeenCalledExactlyOnceWith(request)
  // 请求确实在途，不能再编辑未确认的限速值。
  expect(rate.disabled).toBe(true)
  // 固定有效诊断号，验证本地化提示仍保留可供排查的宿主编号。
  pending.resolve({ error: '写入失败', operationId: 'cafe-1-2', errorCode: 'CONFIG_READ_ONLY' })
  await vi.waitFor(() => expect(submit.disabled).toBe(false))
  expect(rate.value).toBe('1.25')
  expect(document.body.textContent).toContain(`${t('configSave.readOnly')} [诊断 cafe-1-2]`)
  submit.click()
  await vi.waitFor(() => expect(rate.value).toBe('2'))
  expect(save.mock.calls).toEqual([[request], [request]])
  expect(input('networkTimeoutSeconds').value).toBe(String(saved.networkTimeoutSeconds))
  expect(document.body.textContent).toContain(t('download.config.saved'))
})

test('下载设置已写入但未能同步时重新读取，不显示保存成功', async () => {
  // 读回值与输入值不同，不能把未同步的提交直接当成已持久化配置。
  const read = vi.fn<DownloadConfig['read']>().mockResolvedValueOnce(snapshot)
    .mockResolvedValueOnce({ ...snapshot, globalBytesPerSecond: '2097152' })
  const save = vi.fn<DownloadConfig['save']>().mockResolvedValue({
    error: 'native sync failure', errorCode: 'CONFIG_PUBLISHED_UNSYNCED', operationId: 'cafe-1-2',
  })
  const { form, input } = mountSettings({ read, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const rate = input('rate')
  await enter(rate, '1.25')
  form()!.querySelector<HTMLButtonElement>('button[type="submit"]')!.click()
  await vi.waitFor(() => expect(rate.value).toBe('2'))
  expect(document.body.textContent).toContain(`${t('configSave.unsynced')} [诊断 cafe-1-2]`)
  expect(document.body.textContent).not.toContain(t('download.config.saved'))
  expect(read).toHaveBeenCalledTimes(2)
  expect(save).toHaveBeenCalledOnce()
})

test('系统代理默认隐藏地址，手动代理校验后才可保存，切回直连不保留地址', async () => {
  const save = vi.fn<DownloadConfig['save']>().mockImplementation(async value => value)
  const { root, form, input } = mountSettings({ read: async () => snapshot, save })
  await vi.waitFor(() => expect(form()).not.toBeNull())
  const mode = root.querySelector<HTMLSelectElement>('#download-proxy')!
  const submit = root.querySelector<HTMLButtonElement>('button[type="submit"]')!
  // 系统代理只从启动环境读取，界面不展示或推测它的地址。
  expect(mode.value).toBe('system')
  expect(input('proxyAddress')).toBeNull()
  mode.value = 'custom'
  mode.dispatchEvent(new Event('change'))
  await nextTick()
  // 刚切换到自定义时应等用户输入，不能在空地址上立即弹错误通知。
  expect(submit.disabled).toBe(true)
  expect(input('proxyAddress').getAttribute('aria-invalid')).toBe('false')
  // 从粘贴内容中误带的凭据不能进入 IPC 和持久化配置。
  await enter(input('proxyAddress'), 'http://user:password@localhost:8080')
  expect(submit.disabled).toBe(true)
  expect(input('proxyAddress').getAttribute('aria-invalid')).toBe('true')
  expect(save).not.toHaveBeenCalled()
  const proxy = 'http://127.0.0.1:8080'
  await enter(input('proxyAddress'), proxy)
  submit.click()
  await vi.waitFor(() => expect(mode.disabled).toBe(false))
  expect(save).toHaveBeenCalledWith({ ...snapshot, proxy })
  expect(input('proxyAddress').value).toBe(proxy)
  // 手填地址已经成功保存过，切回直连后回执不应再携带该地址。
  mode.value = 'direct'
  mode.dispatchEvent(new Event('change'))
  await nextTick()
  expect(input('proxyAddress')).toBeNull()
  submit.click()
  expect(save).toHaveBeenLastCalledWith({ ...snapshot, proxy: 'direct' })
})
