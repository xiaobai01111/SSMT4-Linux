import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import AppearanceSettings from '@/components/settings/appearance/AppearanceSettings.vue'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { mountSurface } from '../support/mount'
import { button, enter, failure, notice, t } from './fixtures'

// 区分浏览器正在显示的预览和宿主真正保存的值。
function controls(root: HTMLElement) {
  const preview = root.querySelector<HTMLElement>('.content-backdrop')!
  return { preview, range: (name: string) => root.querySelector<HTMLInputElement>('#' + name)!,
    opacity: () => preview.style.getPropertyValue('--content-opacity').trim(),
    blur: () => preview.style.getPropertyValue('--content-blur').trim() }
}

test('拖动仅更新内容预览，取消回到已保存值，松手才写入偏好', async () => {
  // 刻意让回执与请求不同，以观察提交后采用宿主权威值。
  const stored = { ...defaults, appearance: { ...defaults.appearance, contentOpacity: 52 } }
  const set = vi.fn().mockResolvedValue(stored)
  const { root } = await mountSurface(AppearanceSettings, { globals: { ssmt4Preferences: { set } } })
  const { preview, range, opacity } = controls(root)
  // 验证预览层接收实际样式值，不把读数本身当作已应用效果。
  const input = range('contentOpacity')
  expect(preview.parentElement?.getAttribute('aria-label')).toBe(t('settings.appearance.contentPreview'))
  expect(opacity()).toBe('0')
  await enter(input, '33')
  expect(opacity()).toBe('0.33')
  expect(input.getAttribute('aria-valuetext')).toBe('33%')
  expect(set).not.toHaveBeenCalled()

  // 触控取消时不出现错误，也不会把临时遮罩写到磁盘。
  input.dispatchEvent(new Event('pointercancel', { bubbles: true }))
  await nextTick()
  expect(input.value).toBe('0')
  expect(opacity()).toBe('0')
  expect(set).not.toHaveBeenCalled()
  // 仅 change 表示提交；上一次取消不能污染新的请求数值。
  await enter(input, '50')
  input.dispatchEvent(new Event('change', { bubbles: true }))
  await vi.waitFor(() => expect(opacity()).toBe('0.52'))
  expect(set).toHaveBeenCalledExactlyOnceWith('contentOpacity', 50)
  expect(root.querySelector('output[for="contentOpacity"]')?.textContent).toBe('52%')
})

test.each([
  ['CONFIG_PUBLISHED_UNSYNCED', 'configSave.unsynced'],
  ['METADATA_SAVE_UNPROTECTED', 'configSave.unprotected'],
])('偏好收到 %s 后只读取实际值，不重复写入', async (errorCode, message) => {
  const reply = failure('本机配置发布警告')
  const set = vi.fn().mockResolvedValue({ ...reply, errorCode })
  const read = vi.fn().mockResolvedValue({ ...defaults, appearance: { ...defaults.appearance, contentOpacity: 52 } })
  const { root } = await mountSurface(AppearanceSettings, { globals: { ssmt4Preferences: { set, read } } })
  const { range, opacity } = controls(root)
  const input = range('contentOpacity')
  await enter(input, '50')
  input.dispatchEvent(new Event('change', { bubbles: true }))
  await notice(`${t(message)} [诊断 ${reply.operationId}]`)
  expect(opacity()).toBe('0.52')
  expect(set).toHaveBeenCalledExactlyOnceWith('contentOpacity', 50)
  expect(read).toHaveBeenCalledExactlyOnceWith()
})

test('只允许隐藏可选页面，恢复默认不修改主题和窗口行为', async () => {
  const confirmed = { ...defaults, theme: 'light', closeToTray: true } as const
  const set = vi.fn().mockResolvedValueOnce({ ...confirmed, appearance: { ...defaults.appearance, showLinks: false, titlebarHeight: 60 } })
    .mockResolvedValueOnce(confirmed)
  const { root, pinia } = await mountSurface(AppearanceSettings, { globals: { ssmt4Preferences: { set } } })
  const { range } = controls(root)
  // 始终保留固定主页，跟允许隐藏的常用网址开关做对照。
  expect(range('showHome').checked).toBe(true)
  expect(range('showHome').disabled).toBe(true)
  range('showHome').click()
  expect(set).not.toHaveBeenCalled()
  range('showLinks').click()
  await vi.waitFor(() => expect(range('titlebarHeight').getAttribute('aria-valuetext')).toBe('60 px'))
  expect(range('showLinks').checked).toBe(false)

  // 外观重置只恢复这一组；宿主确认的主题和窗口选项不在重置范围。
  button(root, 'settings.appearance.restoreDefaults').click()
  await vi.waitFor(() => expect(range('titlebarHeight').getAttribute('aria-valuetext')).toBe('32 px'))
  expect(range('showLinks').checked).toBe(true)
  expect(set.mock.calls).toEqual([['showLinks', false], ['appearance', 'default']])
  // 直接读取仓库只验证未出现在本页的独立字段。
  const preferences = usePreferencesStore(pinia)
  expect(preferences.values.theme).toBe('light')
  expect(preferences.values.closeToTray).toBe(true)
})

test('离开外观页会丢弃未提交的模糊预览', async () => {
  const visible = ref(true)
  const set = vi.fn()
  const { root } = await mountSurface(() => visible.value ? h(AppearanceSettings) : null,
    { globals: { ssmt4Preferences: { set } } })
  const { range, blur } = controls(root)
  // 从真实滑块产生未提交的输入，而不是预置测试仓库里的草稿。
  await enter(range('contentBlur'), '18')
  expect(blur()).toBe('18px')
  // 切换设置子页不会卸载 Pinia；子组件必须主动撤销草稿。
  visible.value = false
  await nextTick()
  visible.value = true
  await nextTick()
  expect(controls(root).blur()).toBe('0px')
  expect(set).not.toHaveBeenCalled()
})
