import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import DesktopBehavior from '@/components/settings/general/DesktopBehavior.vue'
import GeneralSettings from '@/components/settings/general/GeneralSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { mountSurface } from '../support/mount'
import { button, enter, failure, notice, operationId, t } from './fixtures'

// 常规页保留三个子面板；为独立宿主能力提供最小的合法初始回执。
const paths = { data: '/data', config: '/data/config', logs: '/logs' }
const storage = async () => ({ state: { active: paths, next: paths, pending: false,
  error: null, overrides: { data: null, config: null } } })

test('主题保存期间锁定界面选择，并按宿主语言刷新整个页面', async () => {
  // 延迟写回才能观察挂起状态；立即完成的 IPC 会掩盖窗口锁定行为。
  const theme = Promise.withResolvers<typeof defaults>()
  const set = vi.fn().mockReturnValueOnce(theme.promise)
    .mockResolvedValueOnce({ ...defaults, theme: 'light', language: 'en' })
  const { root } = await mountSurface(GeneralSettings, { globals: {
    ssmt4Preferences: { set, githubToken: async () => false }, ssmt4Desktop: { storage, autostart: async () => false },
  } })
  const light = root.querySelector<HTMLInputElement>('input[name="theme"][value="light"]')!
  const language = root.querySelector<HTMLSelectElement>('#display-language')!
  expect(root.querySelector<HTMLInputElement>('input[name="theme"][value="dark"]')?.checked).toBe(true)
  light.click()
  await nextTick()
  // 宿主尚未写入时不能继续切换语言，避免先后看到不一致的标签。
  expect(language.disabled).toBe(true)
  expect(set).toHaveBeenCalledExactlyOnceWith('theme', 'light')
  theme.resolve({ ...defaults, theme: 'light' })
  await vi.waitFor(() => expect(language.disabled).toBe(false))
  expect(light.checked).toBe(true)
  // 语言改变后已挂载的子面板应一起刷新，而非只翻译当前字段。
  await enter(language, 'en')
  await vi.waitFor(() => expect(root.textContent).toContain('Display language'))
  expect(root.textContent).toContain('Using the anonymous rate limit')
  expect(set).toHaveBeenLastCalledWith('language', 'en')
})

test('只读配置拒绝主题和语言，不重读或更改当前界面', async () => {
  // 用两个独立的拒绝回执区分主题失败与语言失败，防止只回滚前一笔。
  const theme = Promise.withResolvers<IpcFailure>(), languageSave = Promise.withResolvers<IpcFailure>()
  const set = vi.fn().mockReturnValueOnce(theme.promise).mockReturnValueOnce(languageSave.promise)
  const read = vi.fn().mockResolvedValue(defaults)
  const { root } = await mountSurface(GeneralSettings, { globals: {
    ssmt4Preferences: { set, read, githubToken: async () => false }, ssmt4Desktop: { storage, autostart: async () => false },
  } })
  const dark = root.querySelector<HTMLInputElement>('input[name="theme"][value="dark"]')!
  const light = root.querySelector<HTMLInputElement>('input[name="theme"][value="light"]')!
  const language = root.querySelector<HTMLSelectElement>('#display-language')!
  light.click()
  await nextTick()
  theme.resolve({ ...failure('native theme refusal'), errorCode: 'CONFIG_READ_ONLY' })
  await notice(`${t('configSave.readOnly')} [诊断 ${operationId}]`)
  expect(dark.checked).toBe(true)
  expect(light.checked).toBe(false)

  await enter(language, 'en')
  // 语言草稿已提交但尚未确认；拒绝之后现有标签仍按原语言显示。
  languageSave.resolve({ error: 'native language refusal', errorCode: 'CONFIG_READ_ONLY', operationId: 'aa-42-02' })
  await notice(`${t('configSave.readOnly')} [诊断 aa-42-02]`)
  expect(language.value).toBe('zh-CN')
  expect(root.textContent).not.toContain('Display language')
  expect(set.mock.calls).toEqual([['theme', 'light'], ['language', 'en']])
  expect(read).not.toHaveBeenCalled()
})

test('登录项读失败可重试，失败的保存回滚且不影响窗口偏好', async () => {
  const saving = Promise.withResolvers<boolean | IpcFailure>()
  const autostart = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce(true)
    .mockReturnValueOnce(saving.promise).mockResolvedValueOnce(false)
  const savingTray = Promise.withResolvers<typeof defaults>()
  const set = vi.fn().mockReturnValueOnce(savingTray.promise)
    .mockResolvedValueOnce({ ...defaults, closeToTray: true, confirmExit: true })
  const { root } = await mountSurface(DesktopBehavior, { globals: { ssmt4Desktop: { autostart }, ssmt4Preferences: { set } } })
  // 重新读取使用系统实际返回值，不应把未知登录项当成关闭。
  const start = root.querySelector<HTMLInputElement>('#autoStart')!
  const alert = await notice(t('settings.desktop.autostartFailed'))
  button(alert, 'settings.retry').click()
  await vi.waitFor(() => expect(start.checked).toBe(true))
  expect(autostart.mock.calls).toEqual([[], []])

  // 宿主拒绝只回滚登录项，不应写入通用偏好或丢弃这次操作的诊断。
  start.click()
  await nextTick()
  expect(start.checked).toBe(false)
  expect(start.disabled).toBe(true)
  saving.resolve(failure('没有登录项权限'))
  await notice(t('settings.desktop.autostartFailed') + ' [诊断 ' + operationId + ']')
  await vi.waitFor(() => expect(start.checked).toBe(true))
  expect(start.disabled).toBe(false)
  expect(set).not.toHaveBeenCalled()
  // 回滚后的开关应允许再次选择禁用，不必退出再打开设置。
  start.click()
  await nextTick()
  await vi.waitFor(() => expect(start.disabled).toBe(false))
  expect(start.checked).toBe(false)
  expect(autostart.mock.calls).toEqual([[], [], [false], [false]])

  // 窗口偏好等待前一笔写入的回执；点击后立即读取可能仍是旧的启用状态。
  const tray = root.querySelector<HTMLInputElement>('#closeToTray')!
  const exit = root.querySelector<HTMLInputElement>('#confirmExit')!
  tray.click()
  await nextTick()
  expect(exit.disabled).toBe(true)
  savingTray.resolve({ ...defaults, closeToTray: true })
  await vi.waitFor(() => expect(exit.disabled).toBe(false))
  exit.click()
  await vi.waitFor(() => expect(set.mock.calls).toEqual([['closeToTray', true], ['confirmExit', true]]))
  await vi.waitFor(() => expect(exit.disabled).toBe(false))
  expect(tray.checked).toBe(true)
  expect(exit.checked).toBe(true)
  expect(autostart).toHaveBeenCalledTimes(4)
})

test('Flatpak 不可用的登录项会禁用并显示原因，不影响窗口偏好', async () => {
  const autostart = vi.fn().mockResolvedValue({ errorCode: 'AUTOSTART_UNAVAILABLE', error: 'Flatpak 版本不支持登录自启' })
  const { root } = await mountSurface(DesktopBehavior, { globals: { ssmt4Desktop: { autostart }, ssmt4Preferences: { set: vi.fn() } } })
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.desktop.autostartUnavailable')))
  const start = root.querySelector<HTMLInputElement>('#autoStart')!
  expect(start.disabled).toBe(true)
  expect(start.checked).toBe(false)
  expect(root.querySelector<HTMLInputElement>('#closeToTray')?.disabled).toBe(false)
  start.click()
  expect(autostart.mock.calls).toEqual([[]])
})

test('浏览器不提供令牌、存储或窗口的桌面操作', async () => {
  const { root } = await mountSurface(GeneralSettings, { globals: { ssmt4Desktop: undefined, ssmt4Preferences: undefined } })
  // 三个面板各自说明限制，不能靠隐藏整个通用页兜底。
  await notice(t('settings.github.desktopOnly'))
  await notice(t('settings.storage.desktopOnly'))
  await notice(t('settings.desktop.desktopOnly'))
  // 浏览器仍可调整界面；只禁用依赖桌面宿主的控件。
  expect(root.querySelector('input[type="password"]')).toBeNull()
  expect(root.querySelector('#choose-data')).toBeNull()
  const flags = [...root.querySelectorAll<HTMLInputElement>('[role="switch"]')]
  expect(flags.map(flag => flag.disabled)).toEqual([true, true, true])
  expect(root.querySelector<HTMLSelectElement>('#display-language')?.disabled).toBe(false)
})
