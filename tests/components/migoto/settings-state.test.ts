import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { notice } from '../games/fixtures'
import { action, at, desktopMigoto, expectFailure, failure, field, snapshot, t } from './fixtures'

test('浏览器只显示桌面应用提示，不呈现配置操作', async () => {
  // 浏览器缺少整个桌面桥，不等同于已连接但资源目录为空。
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: undefined } })
  expect(at(root, '[role="status"]').textContent).toBe(t('migoto.desktopOnly'))
  expect(root.querySelector('input')).toBeNull()
  expect(root.querySelector('.migoto-packages')).toBeNull()
})

test('读取失败后可重试；缺少来源登记时引导用户同步资源', async () => {
  const pending = Promise.withResolvers<IpcFailure>()
  const migoto = desktopMigoto({ ...snapshot, importers: [] })
  migoto.read.mockReturnValueOnce(pending.promise)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })

  // 首次读取没有可用的宿主快照，不能显示看似可操作的默认配置。
  expect(root.textContent).toContain(t('migoto.loading'))
  expect(root.querySelector('input')).toBeNull()
  pending.resolve(failure)
  // 读取失败给出可检索的诊断编号，不把宿主目录显示给用户。
  const alert = await vi.waitFor(() => at(root, '[role="alert"]'))
  expectFailure(alert, 'migoto.readFailed')
  action(alert, 'settings.retry').click()

  // 读取恢复后仍可缺少资源登记；入口须直达资源检测，而非泛指设置页。
  const link = await vi.waitFor(() => at<HTMLAnchorElement>(root, 'a[href*="section=resource-check"]'))
  expect(link.getAttribute('href')).toBe('/settings?section=resource-check')
  expect(link.parentElement?.textContent).toContain(t('migoto.registryMissing'))
  expect(root.querySelector('[role="alert"]')).toBeNull()
  expect(migoto.read).toHaveBeenCalledTimes(2)
  expect(field<HTMLInputElement>(root, 'migoto.global.title').checked).toBe(true)
  expect(migoto.local).not.toHaveBeenCalled()
})

test('全局开关等待宿主确认，同步范围不符时保持原状态', async () => {
  const disabled = { ...snapshot, enabled: false }
  const pending = Promise.withResolvers<MigotoSnapshot>(), closing = Promise.withResolvers<MigotoSnapshot>()
  const migoto = desktopMigoto(disabled)
  migoto.save.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(snapshot).mockReturnValueOnce(closing.promise)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })
  const toggle = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.global.title'))
  const menus = () => root.querySelector('select, .importer-settings, .migoto-packages, .card-actions')
  expect(menus()).toBeNull()
  expect(migoto.releases).not.toHaveBeenCalled()
  toggle.click()
  await nextTick()

  // 原生开关会先切换，组件应还原到宿主已确认的值，避免让使用者误以为已启用。
  expect(toggle.checked).toBe(false)
  expect(toggle.disabled).toBe(true)
  expect(menus()).toBeNull()
  expect(root.textContent).toContain(t('migoto.saving'))
  expect(migoto.save).toHaveBeenNthCalledWith(1, { enabled: true })
  // 回执虽然没有 error，但仍是旧启用值，因此不能显示成功。
  pending.resolve(disabled)
  await vi.waitFor(() => expect(at(root, '[role="alert"]').textContent).toContain(t('migoto.saveFailed')))
  expect(toggle.checked).toBe(false)
  expect(toggle.disabled).toBe(false)
  expect(menus()).toBeNull()
  expect(migoto.local).not.toHaveBeenCalled()

  // 用户明确再次切换才重试，重新读取不能隐式写入全局开关。
  toggle.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  expect(migoto.save).toHaveBeenNthCalledWith(2, { enabled: true })
  await notice(t('migoto.global.saved'))
  expect(toggle.checked).toBe(true)
  expect(field<HTMLSelectElement>(root, 'migoto.injection.importer').selectedOptions[0]?.textContent).toContain('原神')
  await vi.waitFor(() => expect(root.querySelector('.migoto-packages')).not.toBeNull())
  // 关闭回执到达后卸载整个游戏工作区，再次聚焦也不读取隐藏资源。
  toggle.click()
  await nextTick()
  // 全局清理涉及所有游戏，取消后既不发送 IPC 也不提前卸载当前游戏。
  const confirm = at(root, 'dialog[open]')
  expect(confirm.textContent).toContain(t('migoto.global.disableImpact'))
  action(confirm, 'game.common.cancel').click()
  expect(migoto.save).toHaveBeenCalledTimes(2)
  expect(toggle.checked).toBe(true)
  toggle.click()
  action(confirm, 'migoto.panel.disableAll').click()
  expect(migoto.save).toHaveBeenLastCalledWith({ enabled: false })
  expect(menus()).not.toBeNull()
  closing.resolve(disabled)
  await vi.waitFor(() => expect(menus()).toBeNull())
  expect(root.querySelectorAll('input')).toHaveLength(1)
  expect(toggle.checked).toBe(false)
  const reads = migoto.local.mock.calls.length
  window.dispatchEvent(new Event('focus'))
  await nextTick()
  expect(migoto.local).toHaveBeenCalledTimes(reads)
})

test('全局禁用部分完成时只重读状态，读取失败后可安全重试', async () => {
  const migoto = desktopMigoto()
  const partial = { ...failure, errorCode: 'MIGOTO_CLEANUP_PARTIAL', errorParams: { task: '42', mode: 'dx11' } }
  migoto.save.mockResolvedValueOnce(partial)
  // 第一次补读也可能失败；保留上次值直到用户重试读盘，不能重放保存。
  migoto.read.mockResolvedValueOnce(snapshot).mockResolvedValueOnce({ ...failure, operationId: 'b-2-3' })
    .mockResolvedValueOnce({ ...snapshot, enabled: false })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })
  const toggle = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.global.title'))
  toggle.click()
  // 确认后的部分成功不能用第二次保存去修补。
  action(at(root, 'dialog[open]'), 'migoto.panel.disableAll').click()

  const warning = await notice('无法刷新状态')
  expectFailure(warning, 'migoto.cleanup.partial')
  expect(toggle.checked).toBe(true)
  expect(toggle.disabled).toBe(true)
  action(warning, 'migoto.cleanup.refresh').click()

  // 读回新值要清掉复读失败的提醒，但不能清掉原来的部分清理诊断。
  await vi.waitFor(() => expect(toggle.checked).toBe(false))
  await vi.waitFor(() => expect(document.body.textContent).not.toContain('无法刷新状态'))
  expectFailure(await notice('部分变更可能已经生效'), 'migoto.cleanup.partial')
  expect(root.textContent).not.toContain(t('migoto.global.saved'))
  expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ enabled: false })
  expect(migoto.read).toHaveBeenCalledTimes(3)
})
