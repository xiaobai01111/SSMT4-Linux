import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { SystemDependencies } from '@/desktop/bridge'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { button, t } from './fixtures'

test('通用导航打开独立依赖页，并按本次只读快照呈现检测结果', async () => {
  // 保持首轮请求挂起，观察用户打开页面后、快照返回前的状态。
  const first = Promise.withResolvers<SystemDependencies>()
  const systemDependencies = vi.fn().mockReturnValueOnce(first.promise).mockRejectedValueOnce(new Error('IPC failed'))
    .mockResolvedValueOnce(null).mockResolvedValueOnce({ electron: 'available', bsdtar: 'available' })
  const { root, router } = await mountSurface(SettingsView, { path: '/settings', globals: { ssmt4Desktop: { systemDependencies } } })
  // 从设置导航进入，而不是直接挂载子页；未打开时不应探测本机。
  expect(systemDependencies).not.toHaveBeenCalled()
  root.querySelector<HTMLAnchorElement>('#settings-menu-general a[href="/settings?section=dependency-check"]')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.query.section).toBe('dependency-check'))
  // 路由先于异步设置页完成切换。等到新页面挂载并发出首个探测请求，再取得按钮和状态栏。
  await vi.waitFor(() => expect(systemDependencies).toHaveBeenCalledTimes(1))
  const page = root.querySelector('section[aria-labelledby="settings-page-heading"]')!
  const status = page.querySelector('[role="status"]')!
  const row = (name: string) => [...page.querySelectorAll('li')].find(item => item.querySelector('strong')?.textContent === name)
  const result = (name: string) => row(name)?.querySelector('.badge')?.textContent
  const refresh = button(page, 'settings.system.refresh')
  expect(root.querySelector('#settings-menu-general [aria-current="page"]')?.textContent?.trim()).toBe(t('settings.dependencies.title'))
  expect(refresh.disabled).toBe(true)
  expect(status.textContent).toBe(t('settings.dependencies.checking'))
  // 缺少一项与明确返回 unknown 均是未验证，不能显示为缺失。
  first.resolve({ electron: 'available', bsdtar: 'unavailable', vulkan: 'unknown', umu: 'present' })
  await vi.waitFor(() => expect(status.textContent).toBe(t('settings.dependencies.complete')))
  expect(result('Electron')).toBe(t('settings.dependencies.available'))
  expect(result('bsdtar')).toBe(t('settings.dependencies.unavailable'))
  expect(result('umu-run')).toBe(t('settings.dependencies.present'))
  expect(result('libvulkan.so.1')).toBe(t('settings.dependencies.unknown'))
  expect(result('systemd --user')).toBe(t('settings.dependencies.unknown'))
  expect(row('getent')?.textContent).toContain('/run/current-system/sw/bin/getent')

  // 分别模拟 IPC 拒绝与空回执；两种失败都必须清除旧结果并允许重试。
  for (let attempt = 2; attempt <= 3; attempt++) {
    refresh.click()
    await nextTick()
    await vi.waitFor(() => expect(status.textContent).toBe(t('settings.dependencies.failed')))
    expect(systemDependencies).toHaveBeenCalledTimes(attempt)
    expect(result('bsdtar')).toBe(t('settings.dependencies.unknown'))
    // 空回执来自已运行的 Electron，能确认当前运行时，不能推定其他工具。
    if (attempt === 3) expect(result('Electron')).toBe(t('settings.dependencies.available'))
    expect(refresh.disabled).toBe(false)
  }
  refresh.click()
  await vi.waitFor(() => expect(result('bsdtar')).toBe(t('settings.dependencies.available')))
  expect(systemDependencies.mock.calls).toEqual([[], [], [], []])
})

test('浏览器能查看依赖用途，但没有检测、下载或安装操作', async () => {
  // 浏览器没有可信的宿主桥，深链接仍可读，但不能声称本机满足要求。
  const { root } = await mountSurface(SettingsView, { path: '/settings?section=dependency-check' })
  const page = root.querySelector('section[aria-labelledby="settings-page-heading"]')!
  await vi.waitFor(() => expect(page.querySelector('[role="status"]')?.textContent).toBe(t('settings.dependencies.desktopOnly')))
  expect([...page.querySelectorAll('.badge')].map(badge => badge.textContent))
    .toEqual(Array.from({ length: 15 }, () => t('settings.dependencies.unknown')))
  expect(page.querySelector('button, a')).toBeNull()
})
