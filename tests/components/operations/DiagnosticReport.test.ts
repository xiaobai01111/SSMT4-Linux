import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataStatus } from '@/desktop/bridge'
import type { DiagnosticReportPreview } from '@/desktop/metadata'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { notice } from './dom'
import { mountRecovery, recoveryHost } from './recoveryFixtures'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']
const status: MetadataStatus = {
  reportId: 'previous', directory: '/test/Metadata', startedAt: null, closedAt: null,
  interrupted: null, mode: 'normal', pending: false, items: [],
}
// 每次准备得到不同的句柄，选择目录只能保存当前预览对应的内容。
const id = '1bf61e10-966b-4d55-ab77-8e7605796739'
const newId = 'b8bf8dac-67ca-4ac4-91a3-5cdf87ea063c'
const filename = `ssmt4-diagnostic-${id}.json`
// 保留结尾换行以验证界面不会重排或裁剪宿主给出的报告正文。
const noReceipt = '{\n  "schemaVersion": 1,\n  "receipt": {\n    "status": "noReceipt"\n  }\n}\n'
const missingStore = noReceipt.replace('noReceipt', 'missingStore')

function host(text = noReceipt) {
  // 报告 IPC 独立于恢复检查，即使恢复库读不到也能返回可展示的摘要。
  return {
    ...recoveryHost(status),
    previewDiagnosticReport: vi.fn<Bridge['previewDiagnosticReport']>().mockResolvedValue({ value: { id, text, receipt: text === missingStore ? 'missingStore' : 'noReceipt' } }),
    saveDiagnosticReport: vi.fn<Bridge['saveDiagnosticReport']>(),
  }
}

function control(root: ParentNode, action: 'preview' | 'cancel' | 'save') {
  return root.querySelector<HTMLButtonElement>(`#diagnostic-report-${action}`)!
}

function dialog(root: ParentNode) {
  return root.querySelector<HTMLDialogElement>('dialog#diagnostic-report-dialog')!
}

function body(root: ParentNode) {
  return root.querySelector<HTMLPreElement>('pre#diagnostic-report-text')!
}

// 只在真正打开的对话框里核对报告，隐藏的预渲染结构不算完成。
async function showPreview(root: ParentNode) {
  control(root, 'preview').click()
  await vi.waitFor(() => expect(dialog(root).open).toBe(true))
}

test('等待真实的预览，逐字显示不可信文本；Esc 和取消预览都不请求保存', async () => {
  const metadata = host()
  // 显式推迟宿主回答，区分准备期间的锁定与已经可审阅的预览。
  const pending = Promise.withResolvers<{ value: DiagnosticReportPreview }>()
  metadata.previewDiagnosticReport.mockReturnValueOnce(pending.promise)
  const { root } = await mountRecovery(metadata)
  const prepare = control(root, 'preview')
  expect(root.querySelector('#diagnostic-report-scope')?.textContent).toMatch(/不包含原始日志、路径或个人数据，也不会上传/)
  expect(metadata.previewDiagnosticReport).not.toHaveBeenCalled()
  prepare.click()
  await nextTick()
  expect(prepare.disabled).toBe(true)
  expect(prepare.textContent).toContain('正在准备诊断摘要')
  prepare.click()
  expect(metadata.previewDiagnosticReport).toHaveBeenCalledOnce()
  expect(dialog(root).open).toBe(false)
  expect(metadata.saveDiagnosticReport).not.toHaveBeenCalled()

  // DOM 必须保留原字节对应的文本，包括标记、缩进和结尾换行。
  const text = '{\n  "data": "<mark>untrusted</mark> & text"\n}\n'
  pending.resolve({ value: { id, text, receipt: 'noReceipt' } })
  // 预览必须把形似 HTML 的内容当文本，不能生成可以交互的子元素。
  await vi.waitFor(() => expect(dialog(root).open).toBe(true))
  expect(body(root).textContent).toBe(text)
  expect(body(root).childElementCount).toBe(0)
  // Happy DOM 不会从合成的 Esc 按键触发浏览器默认动作，直接发出原生 cancel 事件。
  dialog(root).dispatchEvent(new Event('cancel', { cancelable: true }))
  await nextTick()
  expect(dialog(root).open).toBe(false)
  expect(document.activeElement).toBe(prepare)
  expect(body(root)).toBeNull()
  await showPreview(root)
  expect(body(root).textContent).toBe(noReceipt)
  expect(dialog(root).textContent).toContain('恢复库中尚未记录检查结果')
  control(dialog(root), 'cancel').click()
  expect(dialog(root).open).toBe(false)
  // 两条退出路径都只丢弃预览，不启动恢复校验或保存。
  expect(metadata.saveDiagnosticReport).not.toHaveBeenCalled()
  expect(metadata.check).not.toHaveBeenCalled()
  expect(notice('已保存诊断摘要')).toBeUndefined()
})

test('降级窗口可用英文预览；取消选择目录保留原预览，不报告成功', async () => {
  const metadata = host(missingStore)
  // 降级模式下恢复状态接口失败，报告预览不能依赖另一份状态快照。
  metadata.status.mockResolvedValue({ error: 'store unavailable' })
  const pending = Promise.withResolvers<{ value: { status: 'cancelled' } }>()
  metadata.saveDiagnosticReport.mockReturnValueOnce(pending.promise).mockResolvedValue({ value: { status: 'saved', filename } })
  const { root, pinia } = await mountSurface(SettingsView, {
    path: '/settings?section=data-recovery',
    globals: { ssmt4Desktop: { metadata, recovery: true, databaseReady: false }, ssmt4Preferences: { set: async () => ({ ...defaults, language: 'en' }) } },
  })
  // 使用真正的语言偏好更新，确保静态说明和弹窗都改用同一种语言。
  await usePreferencesStore(pinia).update(['language', 'en'])
  await vi.waitFor(() => expect(root.querySelector('#diagnostic-report-scope')?.textContent).toContain('Unknown or unrecorded results do not mean everything is OK.'))
  expect(control(root, 'preview').textContent).toContain('Prepare diagnostic summary')
  await showPreview(root)
  expect(dialog(root).textContent).toContain('Diagnostic summary preview')
  expect(body(root).textContent).toBe(missingStore)
  expect(dialog(root).textContent).toContain('No recovery store was found.')
  const save = control(dialog(root), 'save')
  expect(save.textContent).toContain('Choose folder and save')
  // 目录选择由宿主持有，返回前不能重复发出选择或关闭预览。
  save.click()
  await nextTick()
  expect(save.disabled).toBe(true)
  expect(control(dialog(root), 'cancel').disabled).toBe(true)
  expect(dialog(root).textContent).toContain('Waiting for folder selection or save…')
  save.click()
  expect(metadata.saveDiagnosticReport).toHaveBeenCalledExactlyOnceWith(id)
  expect(notice('Diagnostic summary saved')).toBeUndefined()

  pending.resolve({ value: { status: 'cancelled' } })
  await vi.waitFor(() => expect(save.disabled).toBe(false))
  expect(dialog(root).open).toBe(true)
  expect(body(root).textContent).toBe(missingStore)
  expect(notice('Diagnostic summary saved')).toBeUndefined()
  // 取消文件选择不消费句柄，再次保存仍提交同一份已审阅报告。
  save.click()
  await vi.waitFor(() => expect(notice(`Diagnostic summary saved: ${filename}`)).toBeDefined())
  expect(metadata.saveDiagnosticReport.mock.calls).toEqual([[id], [id]])
  expect(metadata.previewDiagnosticReport).toHaveBeenCalledOnce()
  expect(dialog(root).open).toBe(false)
})

test('准备失败显示通用提示，之后可生成预览', async () => {
  const metadata = host()
  // 预览失败走拒绝 Promise 的传输路径；私有原文不得出现在通知里。
  metadata.previewDiagnosticReport.mockRejectedValueOnce(new Error('/private/preview-error'))
  const { root } = await mountRecovery(metadata)
  control(root, 'preview').click()
  const failure = await vi.waitFor(() => {
    const feedback = notice('无法准备诊断摘要，请重试。')
    expect(feedback).toBeDefined()
    return feedback!
  })
  expect(failure.textContent).not.toContain('/private/preview-error')
  expect(dialog(root).open).toBe(false)
  expect(metadata.saveDiagnosticReport).not.toHaveBeenCalled()
  await showPreview(root)
  expect(body(root).textContent).toBe(noReceipt)
})

test('失败可以重试或重新预览；已写入但未确认持久化不报成功', async () => {
  const metadata = host()
  metadata.previewDiagnosticReport.mockResolvedValueOnce({ value: { id, text: noReceipt, receipt: 'noReceipt' } })
    .mockResolvedValueOnce({ value: { id: newId, text: missingStore, receipt: 'missingStore' } })
  const nextFilename = `ssmt4-diagnostic-${newId}.json`
  // 同一句柄的普通失败可以重试，过期后原句柄才必须作废。
  metadata.saveDiagnosticReport
    .mockResolvedValueOnce({ error: '/private/folder', errorCode: 'METADATA_DIAGNOSTIC_REPORT_FAILED' })
    .mockResolvedValueOnce({ error: '/private/unconfirmed', errorCode: 'METADATA_DIAGNOSTIC_REPORT_EXPIRED' })
    .mockResolvedValueOnce({ value: { status: 'publishedUnsynced', filename: nextFilename } })
  const { root } = await mountRecovery(metadata)
  await showPreview(root)
  control(dialog(root), 'save').click()
  const failure = await vi.waitFor(() => {
    const feedback = notice('无法保存诊断摘要')
    expect(feedback).toBeDefined()
    return feedback!
  })
  expect(failure.textContent).not.toContain('/private/folder')
  expect(notice('已保存诊断摘要')).toBeUndefined()
  expect(dialog(root).open).toBe(true)
  expect(body(root).textContent).toBe(noReceipt)
  control(dialog(root), 'save').click()
  await vi.waitFor(() => expect(notice('请先检查所选目录，再准备新的预览')).toBeDefined())
  expect(dialog(root).open).toBe(false)
  expect(notice('已保存诊断摘要')).toBeUndefined()

  // 过期后必须重新准备并取得新句柄，旧报告不得由保存按钮再次发送。
  await showPreview(root)
  expect(body(root).textContent).toBe(missingStore)
  control(dialog(root), 'save').click()
  // 已发布但未同步有独立回执与提示，不能把文件名当作持久化已确认。
  await vi.waitFor(() => expect(notice(`已写入 ${nextFilename}，但无法确认断电后能否保留`)).toBeDefined())
  expect(notice('已保存诊断摘要')).toBeUndefined()
  expect(dialog(root).open).toBe(false)
  expect(metadata.saveDiagnosticReport.mock.calls).toEqual([[id], [id], [newId]])
})
