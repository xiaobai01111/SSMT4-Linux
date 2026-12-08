import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataStatus } from '@/desktop/bridge'
import { button } from './dom'
import { checkbox, confirmDialog, host, initial, mount } from './rebuildFixtures'
import { control } from './recoveryFixtures'

// 同一角色可出现在不同来源，预览和确认都必须区分实际端口。
const profilePreview = {
  blocker: null,
  items: [
    { id: 'bookmarks-file', origin: 'file://', kind: 'browser-bookmarks' },
    { id: 'mod-preferences', origin: 'http://127.0.0.1:4173', kind: 'browser-mod-preferences' },
    { origin: 'http://127.0.0.1:3128', kind: 'browser-bookmarks', reason: '该备份的完整性校验失败' },
    { origin: null, kind: 'browser', reason: '无法核验来源' },
    { id: 'draft', origin: 'http://127.0.0.1:4173', kind: 'browser-draft', reason: '游戏草稿：demo' },
  ],
} satisfies NonNullable<MetadataStatus['browserProfileRebuild']>

test('普通窗口可从部分损坏的浏览器档案选择完整项目，未选项不随待办提交', async () => {
  const value: MetadataStatus = { ...initial, mode: 'normal', browserProfileRebuild: profilePreview, browserProfileRebuiltAt: null }
  const pending = { ...value, pending: true, planProgress: { scope: 'browser', phase: 'queued', items: [] } } satisfies MetadataStatus
  // 阻塞宿主回执，使重复点击测试不会依赖 Promise 完成速度。
  const queue = Promise.withResolvers<{ value: MetadataStatus }>()
  const metadata = host(value)
  metadata.rebuildBrowserProfile.mockReturnValueOnce(queue.promise)
  // 重启回执是发布中，不是恢复档案的最终证明。
  metadata.restart.mockResolvedValueOnce({ value: {
    ...pending, planProgress: { ...pending.planProgress, phase: 'publishing' },
  } })
  const { root } = await mount(metadata, false)
  // 普通窗口也应能看到可选副本，部分来源异常不应隐藏整张预览。
  const card = await vi.waitFor(() => {
    expect(checkbox(root, 'mod-preferences')?.disabled).toBe(false)
    return root.querySelector('#metadata-profile-preview')!
  })
  // 来源是历史端口的规范来源，不是当前窗口地址或书签值。
  expect(card.querySelector('input:checked')).toBeNull()
  expect(control(root, 'profile-rebuild').disabled).toBe(true)
  expect(card.textContent).toContain('该备份的完整性校验失败')
  // 无法解析来源的项目与普通损坏备份都保留原因，但没有可提交标识。
  expect(card.textContent).toContain('未核验的来源')
  expect(card.querySelector('[data-kind="browser"] input:disabled')).not.toBeNull()
  expect(card.querySelector('[data-origin="http://127.0.0.1:3128"] input:disabled')).not.toBeNull()
  expect(card.querySelector('[data-kind="browser-draft"]')?.textContent).toContain('游戏草稿：demo')
  expect(card.textContent).toContain('不会重建业务数据库或更改游戏数据')
  checkbox(card, 'mod-preferences').click()
  await nextTick()

  // 确认框单独披露不可恢复的数据；返回不应触发写入。
  const dialog = await confirmDialog(root, 'profile-rebuild')
  expect(dialog.textContent).toContain('不会恢复 Cookie、登录会话或原始密钥')
  expect(dialog.textContent).toContain('浏览器 Mod 偏好 — http://127.0.0.1:4173')
  expect(dialog.textContent).toContain('保留现存原件与恢复副本')
  expect(dialog.textContent).not.toContain('file://')
  expect(dialog.textContent).not.toContain('游戏草稿：demo')
  button(dialog, '返回').click()
  expect(metadata.rebuildBrowserProfile).not.toHaveBeenCalled()

  // 两次点击只有一次写入，也不会被映射成业务库重建或逐项恢复。
  const submit = control(await confirmDialog(root, 'profile-rebuild'), 'confirm')
  submit.click()
  submit.click()
  await vi.waitFor(() => expect(control(root, 'profile-rebuild').disabled).toBe(true))
  expect(metadata.rebuildBrowserProfile).toHaveBeenCalledExactlyOnceWith({ reportId: value.reportId, items: ['mod-preferences'] })
  expect(metadata.rebuild).not.toHaveBeenCalled()
  expect(metadata.plan).not.toHaveBeenCalled()
  queue.resolve({ value: pending })
  await vi.waitFor(() => expect(control(root, 'cancel')?.disabled).toBe(false))
  // 已保存待办仍不是发布成功；关窗重启需另一次确认。
  expect(control(root, 'profile-rebuild').disabled).toBe(true)
  expect(root.querySelector('#metadata-profile-receipt')).toBeNull()
  expect(metadata.restart).not.toHaveBeenCalled()

  // 取消应释放当前报告，但不能自动重选任何项目。
  control(root, 'cancel').click()
  await vi.waitFor(() => expect(checkbox(card, 'bookmarks-file').disabled).toBe(false))
  expect(control(root, 'profile-rebuild').disabled).toBe(true)
  expect(metadata.cancel).toHaveBeenCalledOnce()
  expect(control(root, 'restart')).toBeNull()
  // 再次选择不同来源，确保重新排队不会沿用已撤销的项目。
  checkbox(card, 'bookmarks-file').click()
  await nextTick()
  control(await confirmDialog(root, 'profile-rebuild'), 'confirm').click()
  expect(metadata.rebuildBrowserProfile).toHaveBeenLastCalledWith({ reportId: value.reportId, items: ['bookmarks-file'] })
  await vi.waitFor(() => expect(control(root, 'restart')?.disabled).toBe(false))
  control(await confirmDialog(root, 'restart'), 'confirm').click()
  expect(metadata.restart).toHaveBeenCalledOnce()
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-scope="browser"][data-phase="publishing"]')?.textContent)
    .toContain('已开始应用'))
  expect(control(root, 'cancel').disabled).toBe(true)
  expect(root.querySelector('#metadata-plan-progress [data-verified]')).toBeNull()
  expect(root.querySelector('#metadata-profile-receipt')).toBeNull()
})

test('浏览器档案没有完整项目时不能确认空集', async () => {
  const empty = { ...initial, browserProfileRebuild: { blocker: null, items: [] } }
  const blocker = '发现另一份浏览器档案'
  const metadata = host({ ...empty, browserProfileRebuild: { ...profilePreview, blocker } })
  metadata.check.mockResolvedValueOnce({ value: empty })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(checkbox(root, 'mod-preferences')?.disabled).toBe(true))
  expect(root.querySelector('#metadata-profile-preview [role="alert"]')?.textContent).toContain(blocker)
  control(root, 'check').click()
  // 即使宿主没有给出全局阻断原因，空档案也不是用户可以确认的项目。
  await vi.waitFor(() => expect(root.querySelector('#metadata-profile-preview')?.textContent).toContain('没有列出可恢复的项目'))
  expect(control(root, 'profile-rebuild').disabled).toBe(true)
  control(root, 'profile-rebuild').click()
  expect(root.querySelector('dialog[open]')).toBeNull()
  expect(metadata.rebuildBrowserProfile).not.toHaveBeenCalled()
})
