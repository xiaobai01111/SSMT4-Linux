import { expect, onTestFinished, test, vi } from 'vitest'
import WelcomeStep from '@/components/onboarding/WelcomeStep.vue'
import { accessPreferences, defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { mountSurface } from '../support/mount'

const version = '4.2.7-dev'

function languageChoice(root: HTMLElement, value: string) {
  return root.querySelector<HTMLInputElement>(`input[name="welcome-language"][value="${value}"]`)!
}

test('展示运行版本和真实品牌，只允许通过偏好切换语言', async () => {
  // 宿主在挂载后交付已保存语言；组件应随真实偏好订阅更新，而非维护副本。
  const read = vi.fn().mockResolvedValue({ ...defaults, language: 'en' })
  const set = vi.fn().mockResolvedValue(defaults)
  const { root, pinia } = await mountSurface(WelcomeStep, { props: { version }, globals: { ssmt4Preferences: { read, set } } })
  const preferences = usePreferencesStore(pinia)
  await preferences.update()
  expect(root.querySelector('h1')?.textContent).toBe('Welcome to SSMT4-Linux')
  expect(root.querySelector('[aria-labelledby="welcome-overview"] dd')?.textContent).toBe(version)
  const src = root.querySelector('img')!.getAttribute('src')!
  // Hash 路由不影响静态桌面解析相对图标地址；不能请求文件系统根目录。
  expect(new URL(src, 'file:///opt/ssmt4/index.html#/settings').href).toBe('file:///opt/ssmt4/icon.png')
  expect(root.querySelector('a, button')).toBeNull()
  // 切换文案与单选项回显必须一致，避免用户重复保存已生效的语言。
  expect(languageChoice(root, 'en').checked).toBe(true)

  languageChoice(root, 'zh-CN').click()
  await vi.waitFor(() => expect(preferences.busy).toBe(false))
  expect(set).toHaveBeenCalledExactlyOnceWith('language', 'zh-CN')
  expect(root.querySelector('h1')?.textContent).toBe('欢迎使用 SSMT4-Linux')
  expect(languageChoice(root, 'zh-CN').checked).toBe(true)
})

test('浏览器切换语言后可从现有偏好存储读回', async () => {
  const key = 'ssmt4.language'
  const previous = window.localStorage.getItem(key)
  onTestFinished(() => {
    // 恢复用例进入前的浏览器偏好，不清除其他设置。
    if (previous === null) window.localStorage.removeItem(key)
    else window.localStorage.setItem(key, previous)
  })
  window.localStorage.removeItem(key)
  const { root } = await mountSurface(WelcomeStep, { props: { version }, globals: { ssmt4Preferences: undefined } })
  languageChoice(root, 'en').click()
  // 独立读回持久化值，而不是只检查页面的乐观更新。
  await vi.waitFor(async () => expect((await accessPreferences())?.language).toBe('en'))
  expect(root.querySelector('h1')?.textContent).toBe('Welcome to SSMT4-Linux')
  expect(languageChoice(root, 'en').checked).toBe(true)
})
