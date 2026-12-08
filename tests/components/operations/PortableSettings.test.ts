import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataBridge, MetadataStatus } from '@/desktop/metadata'
import { mountRecovery, recoveryHost } from './recoveryFixtures'

const base: MetadataStatus = {
  reportId: 'report', directory: '/test/Metadata', startedAt: null, closedAt: null,
  interrupted: null, mode: 'normal', pending: false, items: [],
}
const id = '2e63fea4-a301-4d03-a7d7-40bb6330aff8'
const code = 'b'.repeat(64)
// 两边故意使用不同的游戏 ID，预览必须区分备份内容与本机将被替换的选择。
const preview = {
  status: 'preview' as const, id, sourceId: '48aea0bc2c9d41f6a2426a198c7cc1a2',
  homeGameIds: ['game_a', 'game_b'], homeGameSelected: 'game_b',
  currentHomeGameIds: ['game_local'], currentHomeGameSelected: 'game_local', canApply: true,
}

function fixture() {
  return {
    ...recoveryHost(base),
    exportPortableSettings: vi.fn<MetadataBridge['exportPortableSettings']>(),
    choosePortableSettings: vi.fn<MetadataBridge['choosePortableSettings']>().mockResolvedValue({ value: { status: 'selected', id } }),
    verifyPortableSettings: vi.fn<MetadataBridge['verifyPortableSettings']>().mockResolvedValue({ value: preview }),
    applyPortableSettings: vi.fn<MetadataBridge['applyPortableSettings']>(),
    // 丢弃只释放宿主的导入候选，不读写首页设置。
    discardPortableSettings: vi.fn<MetadataBridge['discardPortableSettings']>().mockResolvedValue(null),
  }
}

function element<T extends HTMLElement = HTMLElement>(root: ParentNode, id: string) {
  return root.querySelector<T>(`#portable-settings-${id}`)!
}

// 导出等待原生文件选择完成，导入则等待宿主记住所选候选；两者不能假定弹窗同步打开。
async function openPortableDialog(root: ParentNode, kind: 'import' | 'export') {
  element(root, kind).click()
  const dialog = element<HTMLDialogElement>(root, 'dialog')
  await vi.waitFor(() => expect(dialog.open).toBe(true))
  return dialog
}

async function enterCode(dialog: HTMLDialogElement, text: string) {
  const input = element<HTMLInputElement>(dialog, 'code')
  input.value = text
  // 通过真实输入事件提交恢复码，不直接写组件状态。
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await nextTick()
  element(dialog, 'verify').click()
}

test('本机目录取消不显示保存回执；保存后独立显示恢复码，关闭即移除', async () => {
  const metadata = fixture()
  const filename = `ssmt4-settings-${id}.json`
  metadata.exportPortableSettings.mockResolvedValueOnce({ value: { status: 'cancelled' } })
    .mockResolvedValueOnce({ value: { status: 'saved', filename, recoveryCode: code } })
  const { root } = await mountRecovery(metadata)
  expect(element(root, 'scope').textContent).toContain('不会还原脚本、已安装游戏文件')
  // 选择器取消既不能打开保存回执，也不能在窗口上留下恢复码。
  element(root, 'export').click()
  await vi.waitFor(() => expect(element(root, 'status').textContent).toContain('没有选定或写入文件'))
  expect(element<HTMLDialogElement>(root, 'dialog').open).toBe(false)
  expect(root.textContent).not.toContain(code)
  const dialog = await openPortableDialog(root, 'export')
  expect(dialog.textContent).toContain(filename)
  expect(dialog.textContent).toContain('分开保管')
  expect(element(dialog, 'backup-code').textContent).toBe(code)
  // 恢复码只在这次完成弹窗可见；关窗后不能留给下一次操作。
  element(dialog, 'cancel').click()
  await nextTick()
  expect(root.textContent).not.toContain(code)
  expect(document.activeElement).toBe(element(root, 'export'))
})

test('先核验来源和新旧选择；取消不创建待办，确认仅排队并刷新进度', async () => {
  const metadata = fixture()
  // 同一文件先用错误码校验，再用正确码核对内容，避免把选中文件等同于已验证。
  metadata.verifyPortableSettings.mockResolvedValueOnce({ value: { status: 'failed' } })
  metadata.applyPortableSettings.mockResolvedValueOnce({ value: { status: 'queued' } })
  const { root } = await mountRecovery(metadata)
  let dialog = await openPortableDialog(root, 'import')
  expect(element<HTMLButtonElement>(dialog, 'verify').disabled).toBe(true)
  await enterCode(dialog, 'a'.repeat(64))
  await vi.waitFor(() => expect(dialog.querySelector('[role=alert]')?.textContent).toContain('无法验证此文件'))
  expect(element<HTMLInputElement>(dialog, 'code').value).toBe('')
  await enterCode(dialog, code)
  await vi.waitFor(() => expect(element(dialog, 'incoming').textContent).toContain('选中的游戏：game_b'))
  expect(element(dialog, 'current').textContent).toContain('选中的游戏：game_local')
  expect(dialog.textContent).toContain(preview.sourceId)
  // 来源标识和恢复码只能核对内容，不能向用户证明备份提供者身份。
  expect(dialog.textContent).toContain('不能确认是谁提供了它')
  expect(metadata.applyPortableSettings).not.toHaveBeenCalled()
  // 第一次已验证候选仍由用户取消，不能占用后续待办槽。
  element(dialog, 'cancel').click()
  expect(metadata.discardPortableSettings).toHaveBeenCalledWith(id)
  expect(metadata.applyPortableSettings).not.toHaveBeenCalled()
  dialog = await openPortableDialog(root, 'import')
  await enterCode(dialog, code)
  await vi.waitFor(() => expect(element(dialog, 'apply')).toBeTruthy())
  element(dialog, 'apply').click()
  // 队列回执触发一次进度读取，不启动重启，也没有已还原的读回结果。
  await vi.waitFor(() => expect(element(root, 'status').textContent).toContain('还原尚未应用'))
  expect(metadata.applyPortableSettings).toHaveBeenCalledExactlyOnceWith(id)
  expect(metadata.restart).not.toHaveBeenCalled()
  expect(metadata.status).toHaveBeenCalledTimes(2)
  expect(element(root, 'readback')).toBeNull()
})

test('坏索引只能查看；未设置首页仍可确认，过期确认须重新选择', async () => {
  const metadata = fixture()
  // null 表示宿主无法核验；空数组表示已成功读取且首页本来为空。
  metadata.verifyPortableSettings.mockResolvedValueOnce({ value: { ...preview, currentHomeGameIds: null,
    currentHomeGameSelected: null, canApply: false } })
    .mockResolvedValueOnce({ value: { ...preview, currentHomeGameIds: [], currentHomeGameSelected: null } })
  metadata.applyPortableSettings.mockResolvedValueOnce({ value: { status: 'stale' } })
  const { root } = await mountRecovery(metadata)
  let dialog = await openPortableDialog(root, 'import')
  await enterCode(dialog, code)
  await vi.waitFor(() => expect(dialog.textContent).toContain('无法核验本机当前设置'))
  expect(dialog.textContent).toContain('可以在可正常工作的安装中导入')
  expect(element(dialog, 'apply')).toBeNull()
  element(dialog, 'cancel').click()
  dialog = await openPortableDialog(root, 'import')
  await enterCode(dialog, code)
  await vi.waitFor(() => expect(element(dialog, 'apply')).toBeTruthy())
  expect(element(dialog, 'current').textContent).toContain('本机尚未设置首页游戏')
  expect(element(dialog, 'current').textContent).not.toContain('无法核验')
  element(dialog, 'apply').click()
  // 过期候选须回到文件选择，不应保留一份可再次应用的旧确认。
  await vi.waitFor(() => expect(element(root, 'status').textContent).toContain('重新选择及验证备份'))
  expect(dialog.open).toBe(false)
  expect(element(root, 'readback')).toBeNull()
})
