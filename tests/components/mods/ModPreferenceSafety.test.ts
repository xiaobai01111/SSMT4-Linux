import { IDBFactory } from 'fake-indexeddb'
import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { modPreferenceDefaults } from '@/features/mods/model'
import { checkBrowserStorage } from '@/features/storage/browser'
import { button, element, localReady, mountMods, notifications, sectionTab, t, workspaceHost } from './workspace'

const key = 'ssmt4.mod-preferences.v1'
const settings = '/mods?tab=settings'
const saved = { ...modPreferenceDefaults(), autoEnableOnImport: false, localSort: 'name' as const }

function preparePreview(text = JSON.stringify(saved)) {
  // 每个用例仅占用自己的偏好键，保留其他页面的浏览器状态。
  localStorage.setItem(key, text)
  onTestFinished(() => localStorage.removeItem(key))
}

// 只替换跨进程调用，读取、投影、写入队列和初始握手都使用实际模块。
async function desktop(data: () => Promise<unknown>) {
  const request = vi.fn(async (action: string, _body: unknown) => action === 'start' ? { mode: 'normal' } : data())
  vi.stubGlobal('ssmt4BrowserStorage', { request, onClose: vi.fn() })
  vi.stubGlobal('indexedDB', new IDBFactory())
  await checkBrowserStorage('start')
  return request
}

test('桌面只提交单项偏好及原基线，文件夹导入不携带启用值', async () => {
  // 让第二笔调用保持等待，观察保存和切换标签同时发生时的禁用状态。
  const submitted = Promise.withResolvers<unknown>()
  let first = true
  const request = await desktop(async () => {
    if (!first) return submitted.promise
    first = false
    return { value: saved }
  })
  const host = workspaceHost()
  const { root } = await mountMods(host, settings)
  const details = element<HTMLInputElement>(root, 'input[id$="-showModDetails"]')
  await vi.waitFor(() => expect(request).toHaveBeenCalledWith('data', { role: 'mod-preferences', edit: null }))
  // 发起 IPC 并不代表读取已经完成，用与占位值不同的排序确认页面已取得基线。
  await vi.waitFor(() => expect(element<HTMLSelectElement>(root, 'select[id$="-local-sort"]').value).toBe('name'))
  details.click()
  const patch = { showModDetails: false }
  await vi.waitFor(() => expect(request).toHaveBeenLastCalledWith('data', { role: 'mod-preferences', edit: { expected: saved, patch } }))
  sectionTab(root, 'local').click()
  const folder = await vi.waitFor(() => button(root, 'mods.local.importMod'))
  // 确认新偏好前不能按旧值发起文件夹导入，成功后触发实际 UI 入口。
  expect(folder.disabled).toBe(true)
  submitted.resolve({ value: { ...saved, ...patch } })
  const panel = await localReady(root)
  button(panel, 'mods.local.importMod').click()
  await vi.waitFor(() => expect(host.modManagement.mods.mock.calls.at(-1)?.[2]).toEqual({ kind: 'import' }))
  expect(localStorage.getItem(key)).toBeNull()
})

test('读取失败后不接受保存或导入，重试只重新读取', async () => {
  const request = await desktop(async () => null)
  const host = workspaceHost()
  const { root } = await mountMods(host, settings)
  const failed = t('settings.preferences.readFailed')
  await vi.waitFor(() => expect(notifications(failed)).toHaveLength(1))
  // 本地基线不可用时也要阻止恢复默认值。
  expect(button(root, 'mods.settings.resetDefaults').disabled).toBe(true)
  const details = element<HTMLInputElement>(root, 'input[id$="-showModDetails"]')
  expect(details.disabled).toBe(true)
  details.click()
  sectionTab(root, 'local').click()
  const folder = await vi.waitFor(() => button(root, 'mods.local.importMod'))
  expect(folder.disabled).toBe(true)
  folder.click()
  expect(host.modManagement.mods.mock.calls.every(call => call[2].kind === 'list')).toBe(true)
  expect(request).toHaveBeenCalledTimes(2)
  // 给重读返回有效结果。不可用期间的点击不能在重试成功后自动发起操作。
  request.mockResolvedValueOnce({ value: saved })
  button(notifications(failed)[0]!, 'game.common.retry').click()
  await localReady(root)
  expect(request).toHaveBeenCalledTimes(3)
  expect(request).toHaveBeenLastCalledWith('data', { role: 'mod-preferences', edit: null })
})

for (const fault of ['getItem', 'json']) {
  test(`预览读取异常 ${fault} 时保留原值，不能用默认值重写原件`, async () => {
    const raw = fault === 'json' ? '{' : JSON.stringify(saved)
    preparePreview(raw)
    // 绕过故障注入读取原件，确保失败后没有补写默认值。
    const originalValue = localStorage.getItem.bind(localStorage)
    let failed = false
    // 只拒绝首次读取，真实代码若错误地二次读写将会成功并被检测到。
    if (fault === 'getItem') {
      vi.spyOn(localStorage, 'getItem').mockImplementation(name => {
        if (!failed && name === key) {
          failed = true
          throw new Error('unavailable')
        }
        return originalValue(name)
      })
    }
    const { root } = await mountMods(workspaceHost(), settings)
    await vi.waitFor(() => expect(notifications(t('settings.preferences.readFailed'))).toHaveLength(1))
    element<HTMLInputElement>(root, 'input[id$="-showModDetails"]').click()
    await nextTick()
    expect(originalValue(key)).toBe(raw)
  })
}

test('预览的单项编辑保留打开表单后发生的其他字段变更', async () => {
  const initial = JSON.stringify(modPreferenceDefaults())
  preparePreview(initial)
  const { root } = await mountMods(workspaceHost(), settings)
  // 等待打开设置后，模拟另一方关闭自动启用，当前窗口只编辑显示选项。
  const changed = JSON.stringify(saved)
  localStorage.setItem(key, changed)
  element<HTMLInputElement>(root, 'input[id$="-showModDetails"]').click()
  await vi.waitFor(() => expect(localStorage.getItem(key)).toBe(JSON.stringify({ ...saved, showModDetails: false })))
})

test('桌面无观测桥不能使用预览偏好或向其回写', async () => {
  // 与网页预览不同，正式桌面会明确提供 recovery 布尔值。
  preparePreview()
  const { root } = await mountMods({ ...workspaceHost(), recovery: false }, settings)
  await vi.waitFor(() => expect(notifications(t('settings.preferences.readFailed'))).toHaveLength(1))
  expect(element<HTMLInputElement>(root, 'input[id$="-showModDetails"]').disabled).toBe(true)
  const expected = JSON.stringify(saved)
  expect(localStorage.getItem(key)).toBe(expected)
})

test('落盘成功但元数据确认丢失时展示保存回执，不重复提交', async () => {
  const request = await desktop(async () => ({ value: saved }))
  const { root } = await mountMods(workspaceHost(), settings)
  const details = element<HTMLInputElement>(root, 'input[id$="-showModDetails"]')
  await vi.waitFor(() => expect(details.disabled).toBe(false))
  // 这笔写入有真实正文回执。重放会重复修改原件，按失败回退则会显示旧值。
  request.mockResolvedValueOnce({ value: { ...saved, showModDetails: false }, unprotected: true })
  details.click()
  await vi.waitFor(() => expect(notifications(t('dataRecovery.browserSaveUnprotected'))).toHaveLength(1))
  expect(details.checked).toBe(false)
  expect(request).toHaveBeenCalledTimes(3)
})
