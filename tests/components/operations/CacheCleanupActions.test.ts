import { createPinia, disposePinia } from 'pinia'
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { createApp, nextTick, onBeforeUnmount, ref, useTemplateRef } from 'vue'
import type { CacheBridge, CachePage, CacheSummary } from '@/features/storage/cache'
import CacheCleanupActions from '@/components/settings/maintenance/cache/CacheCleanupActions.vue'
import { useFeedbackNotice } from '@/composables/useFeedbackNotice'
import { useUiText } from '@/composables/useUiText'
import { showNotification } from '@/features/feedback/notifications'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'

// 保留通知的真实响应式调度，只观察最终送往呈现层的内容。
vi.mock('@/features/feedback/notifications', () => ({ showNotification: vi.fn(() => ({ close: vi.fn() })) }))
beforeEach(() => {
  vi.clearAllMocks()
  // 独立挂载不经过 Nuxt，显式提供组件使用的自动导入。
  for (const [key, value] of Object.entries({ onBeforeUnmount, ref, useTemplateRef, useFeedbackNotice, useUiText })) {
    vi.stubGlobal(key, value)
  }
})
afterEach(() => vi.unstubAllGlobals())

const scanId = '1-2-1', cleanupId = '1-2-2'
// 扫描摘要中的候选数量只决定能否打开弹窗，不是执行授权。
const summary: CacheSummary = {
  items: 1, displayRows: 1, files: 3, safeItems: 1, retainedItems: 0, allocated: '2048', estimated: '2048',
  safe: '2048', retained: '0', inUse: '0', recoveryRequired: '0', unknown: '0', shared: '0',
  capacity: { limit: '0', over: '0', protected: '0', reasons: [] }, sources: [],
}
const page: CachePage = { items: [{
  id: '0', count: 1, source: 'download', taskId: null, label: '下载', name: '缓存目录',
  gameDownloadBlock: false, groupId: '0', groupFiles: 3, groupAllocated: '2048', state: 'Safe',
  selectable: true, reason: '', allocated: '2048', estimated: '2048', shared: false, directory: true, orphaned: false,
}], next: null }
// 选中模式先签发空预览编号，加入勾选后才返回可清理项目和估算。
const empty = { previewId: '1-3-1', projects: 0, items: 0, files: 0, estimated: '0', retained: '0', retainedItems: 0 }
const eligible = { ...empty, projects: 1, items: 1, files: 3, estimated: '2048', retained: '2048', retainedItems: 1 }

function desktopCache() {
  // 盘点、预览和执行各使用独立编号，终态回执不需要定时轮询。
  return {
    scan: vi.fn<CacheBridge['scan']>().mockResolvedValue({ value: { operationId: scanId } }),
    status: vi.fn<CacheBridge['status']>().mockResolvedValue({
      value: { operationId: scanId, phase: 'complete', processed: 1, issues: [], issueCount: 0 },
    }),
    summary: vi.fn<CacheBridge['summary']>().mockResolvedValue({ value: summary }),
    page: vi.fn<CacheBridge['page']>().mockResolvedValue({ value: page }),
    preview: vi.fn<CacheBridge['preview']>().mockResolvedValue({ value: empty }),
    previewAdd: vi.fn<CacheBridge['previewAdd']>(),
    cleanSafe: vi.fn<CacheBridge['cleanSafe']>().mockResolvedValue({ value: { operationId: cleanupId } }),
    cleanConfirm: vi.fn<CacheBridge['cleanConfirm']>().mockResolvedValue({ value: { operationId: cleanupId } }),
    cleanStatus: vi.fn<CacheBridge['cleanStatus']>().mockResolvedValue({ value: {
      operationId: cleanupId, phase: 'complete', total: 1, processed: 1, deleted: 1, skipped: 0, failed: 0,
      issues: [], issueCount: 0, rescanId: null,
    } }),
  }
}

async function mountCleanup(cache: ReturnType<typeof desktopCache>) {
  vi.stubGlobal('ssmt4Desktop', { cache })
  const pinia = createPinia(), store = useCacheManagementStore(pinia)
  // 与父级列表使用同一份已盘点快照，勾选也走列表调用的公开动作。
  await store.scan()
  // 根节点必须接入文档，否则 Happy DOM 不会执行提交按钮的默认行为。
  const root = document.body.appendChild(document.createElement('div'))
  const app = createApp(CacheCleanupActions).use(pinia)
  app.mount(root)
  onTestFinished(() => { app.unmount(); disposePinia(pinia); root.remove() })
  const dialog = root.querySelector('dialog')!
  const [selected, all] = root.querySelectorAll<HTMLButtonElement>('button[aria-haspopup="dialog"]')
  return { store, dialog, selected, all, confirm: dialog.querySelector<HTMLButtonElement>('button[type="submit"]')!,
    cancel: dialog.querySelector<HTMLButtonElement>('button[type="button"]')! }
}

function expectBlocked(confirm: HTMLButtonElement, cache: ReturnType<typeof desktopCache>) {
  expect(confirm.disabled).toBe(true)
  confirm.click()
  // 不依赖按钮禁用拦截其他提交路径，表单自身也不能发送确认。
  confirm.form!.requestSubmit()
  expect(cache.cleanConfirm).not.toHaveBeenCalled()
  expect(cache.cleanSafe).not.toHaveBeenCalled()
}

test('取消后保留勾选，再次确认只使用最新一批预览', async () => {
  const cache = desktopCache(), latest = Promise.withResolvers<Awaited<ReturnType<CacheBridge['previewAdd']>>>()
  cache.preview.mockResolvedValueOnce({ value: empty }).mockResolvedValueOnce({ value: { ...empty, previewId: '1-3-3' } })
  cache.previewAdd.mockResolvedValueOnce({ value: { ...eligible, previewId: '1-3-2', estimated: '1024',
    retained: '0', retainedItems: 0 } }).mockReturnValueOnce(latest.promise)
  const { store, dialog, selected, cancel, confirm } = await mountCleanup(cache)
  expect(store.toggle('0', true)).toBe(true)
  await nextTick()
  selected.click()
  await vi.waitFor(() => expect(confirm.disabled).toBe(false))
  expect(dialog.textContent).toContain('1 KiB')
  // 首轮即使有合格项目，用户取消也不能提交清理。
  cancel.click()
  expect(dialog.open).toBe(false)
  expect(cache.cleanConfirm).not.toHaveBeenCalled()

  // 第二轮批量回执仍在路上时，首轮估算和确认资格都不能沿用。
  selected.click()
  await vi.waitFor(() => expect(cache.previewAdd).toHaveBeenNthCalledWith(2, '1-3-3', ['0']))
  expect(cache.preview).toHaveBeenNthCalledWith(2, scanId, 'selected')
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain('确认清理所选项目')
  expect(dialog.querySelector('[role="status"]')?.textContent).toContain('正在生成清理预览')
  expect(dialog.querySelector('dl')).toBeNull()
  expectBlocked(confirm, cache)

  // 宿主可能重新判定保留期，警告与执行授权均应取最新批次。
  latest.resolve({ value: { ...eligible, previewId: '1-3-4' } })
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('warning', '确认清理',
    expect.objectContaining({ text: '将提前清理保留期内的 1 项（2 KiB）。' })))
  expect(Array.from(dialog.querySelectorAll('dd'), cell => cell.textContent)).toEqual(['1', '1', '3', '2 KiB'])
  expect(confirm.disabled).toBe(false)
  confirm.click()
  expect(dialog.open).toBe(false)
  expect(cache.cleanConfirm).toHaveBeenCalledExactlyOnceWith('1-3-4', true)
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('success', '临时文件清理', expect.stringContaining('清理完成')))
})

test('全部未使用项以宿主的空预览为准，不能执行', async () => {
  const cache = desktopCache()
  const { all, dialog, confirm } = await mountCleanup(cache)
  // 宿主可能在扫描后重新判定资格；空预览不是过期或读取失败。
  all.click()
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('info', '确认清理',
    expect.objectContaining({ text: '此范围没有可清理的项目。' })))
  expect(dialog.textContent).toContain('确认清理全部未使用项')
  expect(dialog.open).toBe(true)
  expect(cache.preview).toHaveBeenCalledExactlyOnceWith(scanId, 'allUnused')
  expect(cache.previewAdd).not.toHaveBeenCalled()
  expectBlocked(confirm, cache)
})

test('生成预览失败时显示诊断且不开放确认', async () => {
  const cache = desktopCache()
  cache.preview.mockResolvedValueOnce({ error: '无法读取文件元数据', operationId: '1-2-3' })
  const { all, dialog, confirm } = await mountCleanup(cache)
  all.click()
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('error', '确认清理',
    expect.objectContaining({ text: '无法生成清理预览，请重新扫描后重试。 [诊断 1-2-3]' })))
  expectBlocked(confirm, cache)
  // 原生取消事件与取消按钮共用失效逻辑；确认框不能继续留在顶层。
  dialog.dispatchEvent(new Event('cancel', { cancelable: true }))
  expect(dialog.open).toBe(false)
})
