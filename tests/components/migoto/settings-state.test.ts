import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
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
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto } } })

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
  expect(field<HTMLInputElement>(root, 'migoto.global.title').checked).toBe(false)
  expect(migoto.local).not.toHaveBeenCalled()
})

test('全局开关等待宿主确认，同步范围不符时保持原状态', async () => {
  const pending = Promise.withResolvers<MigotoSnapshot>()
  const migoto = desktopMigoto()
  migoto.save.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({ ...snapshot, enabled: true })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto } } })
  const toggle = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.global.title'))
  toggle.click()
  await nextTick()

  // 原生开关会先切换，组件应还原到宿主已确认的值，避免让使用者误以为已启用。
  expect(toggle.checked).toBe(false)
  expect(toggle.disabled).toBe(true)
  expect(field<HTMLSelectElement>(root, 'migoto.injection.importer').disabled).toBe(true)
  expect(root.textContent).toContain(t('migoto.saving'))
  expect(migoto.save).toHaveBeenNthCalledWith(1, { enabled: true })
  // 回执虽然没有 error，但仍是旧启用值，因此不能显示成功。
  pending.resolve(snapshot)
  await vi.waitFor(() => expect(at(root, '[role="alert"]').textContent).toContain(t('migoto.saveFailed')))
  expect(toggle.checked).toBe(false)
  expect(toggle.disabled).toBe(false)

  // 用户明确再次切换才重试，重新读取不能隐式写入全局开关。
  toggle.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  expect(migoto.save).toHaveBeenNthCalledWith(2, { enabled: true })
  expect(root.textContent).toContain(t('migoto.global.saved'))
  expect(root.textContent).toContain(t('migoto.global.enabled'))
})
