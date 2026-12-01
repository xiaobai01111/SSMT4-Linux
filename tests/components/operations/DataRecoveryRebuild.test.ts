import { expect, test, vi } from 'vitest'
import { ref } from 'vue'
import type { MetadataStatus } from '@/desktop/bridge'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']

// 预览含四种来源；需重新配置的列表只认角色，不能显示凭据或参数值。
const preview = {
  blocker: null,
  items: [
    { kind: 'game_launch_profiles', key: 'demo', status: 'trusted', needsConfiguration: ['arguments'] },
    { kind: 'game_directory_imports', key: 'demo', status: 'original', needsConfiguration: [] },
    { kind: 'database', key: '*', status: 'unavailable', needsConfiguration: [] },
    { kind: 'download-history', key: 'archive', status: 'archive', needsConfiguration: [] },
  ],
} satisfies NonNullable<MetadataStatus['rebuild']>
const initial: MetadataStatus = {
  reportId: 'a'.repeat(64), directory: '/test/Metadata', startedAt: null, closedAt: null,
  interrupted: false, mode: 'recovery', pending: false, items: [], rebuild: preview, rebuiltAt: null,
}

// 预览与待办共享报告，不得仅凭待办或重启请求显示发布成功。
function host(value = initial) {
  const pending = { ...value, pending: true }
  return {
    // 页面首次挂载只读宿主最近的回执；重新校验是独立的用户操作。
    status: vi.fn<Bridge['status']>().mockResolvedValue({ value }),
    check: vi.fn<Bridge['check']>().mockResolvedValue({ value }),
    plan: vi.fn<Bridge['plan']>(),
    rebuild: vi.fn<Bridge['rebuild']>().mockResolvedValue({ value: pending }),
    cancel: vi.fn<Bridge['cancel']>().mockResolvedValue({ value }),
    restart: vi.fn<Bridge['restart']>().mockResolvedValue({ value: pending }),
  }
}

// 受限启动刻意从非恢复深链接进入，不依赖调用方选择了正确路由。
function mount(metadata: Omit<Bridge, 'history'>, recovery = true) {
  return mountSurface(SettingsView, {
    path: recovery ? '/settings?section=system-info' : '/settings?section=data-recovery',
    globals: { useState: () => ref(recovery), ssmt4Desktop: { metadata } },
  })
}

function control(root: ParentNode, action: string) {
  return root.querySelector<HTMLButtonElement>(`#metadata-${action}`)!
}

// 等真实对话框打开再按确认，隐藏在 DOM 里的控件不代表用户已批准。
async function confirmDialog(root: ParentNode, action: 'rebuild' | 'restart') {
  control(root, action).click()
  const selector = '#metadata-confirmation[open]'
  await vi.waitFor(() => expect(root.querySelector(selector)).not.toBeNull())
  return root.querySelector<HTMLDialogElement>(selector)!
}

test('受阻的重建仍预览可恢复值和缺失项，但不能确认', async () => {
  const blocker = '存在未结束的下载任务'
  const metadata = host({ ...initial, rebuild: { ...preview, blocker } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'rebuild')?.disabled).toBe(true))
  const card = root.querySelector('#metadata-rebuild-preview')!
  const row = (status: string) => card.querySelector(`[data-rebuild-status="${status}"]`)?.textContent
  expect(card.querySelector('[role="alert"]')?.textContent).toContain(blocker)
  expect(row('trusted')).toContain('可信恢复副本')
  expect(row('trusted')).toContain('需重新配置： arguments')
  expect(row('original')).toContain('已校验的旧库数据')
  // 通配项不是可执行键，而是对其余无法归档值的说明。
  expect(row('unavailable')).toContain('其他数据库数据')
  expect(row('unavailable')).toContain('无法恢复')
  expect(row('archive')).toContain('仅保留归档')
  control(root, 'rebuild').click()
  expect(root.querySelector('dialog[open]')).toBeNull()
  expect(metadata.rebuild).not.toHaveBeenCalled()
})

test('受限启动中只有明确确认才保存重建待办，取消和重启复用待办流程', async () => {
  const metadata = host()
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'rebuild')?.disabled).toBe(false))
  const dialog = await confirmDialog(root, 'rebuild')
  expect(dialog.textContent).toContain('同一存储卷')
  expect(dialog.textContent).toContain('保留现存的原数据库及其随附日志')
  expect(dialog.textContent).toContain('不重放归档历史，也不启动任务')
  // 返回只关闭审阅，不发送请求；允许随后用同一份预览另行确认。
  button(dialog, '返回').click()
  expect(metadata.rebuild).not.toHaveBeenCalled()

  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  // 重建不会提交任何逐项选择，也不能代替用户确认重启。
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  expect(metadata.rebuild).toHaveBeenCalledExactlyOnceWith(initial.reportId)
  expect(metadata.plan).not.toHaveBeenCalled()
  expect(metadata.restart).not.toHaveBeenCalled()
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(root.querySelector('#metadata-rebuild-receipt')).toBeNull()

  control(root, 'cancel').click()
  await vi.waitFor(() => expect(control(root, 'rebuild').disabled).toBe(false))
  expect(metadata.cancel).toHaveBeenCalledOnce()
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  control(await confirmDialog(root, 'restart'), 'confirm').click()
  expect(metadata.restart).toHaveBeenCalledOnce()
  // 重启回复仍表示旧窗口收到请求，不代表下一会话已成功发布。
  await vi.waitFor(() => expect(control(root, 'restart').disabled).toBe(false))
  expect(root.querySelector('#metadata-rebuild-receipt')).toBeNull()
})

test('重启后的普通窗口直接读取宿主发布回执，不需要再次校验', async () => {
  const rebuiltAt = 1712345000456
  // 新会话没有旧窗口的待办和本地状态，只依赖原生落盘的回执。
  const metadata = host({ ...initial, mode: 'normal', rebuild: undefined, rebuiltAt })
  const { root } = await mount(metadata, false)
  // 启停时间按 Unix 秒展示，发布回执按毫秒，不能使用同一转换。
  await vi.waitFor(() => expect(root.querySelector('#metadata-rebuild-receipt')?.textContent)
    .toContain(new Date(rebuiltAt).toLocaleString('zh-CN')))
  expect(metadata.check).not.toHaveBeenCalled()
})

test('重建报告过期后只能提交重新校验所得的预览', async () => {
  const metadata = host()
  const fresh = { ...initial, reportId: 'c'.repeat(64) }
  // 变更来自宿主才可判为过期；保留诊断号，不展示底层文本。
  metadata.rebuild.mockResolvedValueOnce({ error: 'private diagnostic', errorCode: 'METADATA_REPORT_STALE', operationId: 'rebuild-stale' })
  metadata.check.mockResolvedValueOnce({ value: fresh })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'rebuild')?.disabled).toBe(false))
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  await vi.waitFor(() => expect(notice('报告已过期，请重新校验并查看新报告后继续。 [诊断 rebuild-stale]')).toBeDefined())
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(control(root, 'restart')).toBeNull()
  expect(root.textContent).not.toContain('private diagnostic')

  control(root, 'check').click()
  await vi.waitFor(() => expect(control(root, 'rebuild').disabled).toBe(false))
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  expect(metadata.rebuild.mock.calls).toEqual([[initial.reportId], [fresh.reportId]])
})
