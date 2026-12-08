import schema from '../../electron/desktop/appearance.json' with { type: 'json' }
import { appearanceSnapshot } from '../../electron/desktop/appearance.mjs'
import type { IpcFailure } from './bridge'
import { handledFailure, pollRecovered } from '../diagnostics/operations.ts'

export const appearanceRanges = schema.ranges
export type RangeKey = keyof typeof appearanceRanges
export type SwitchKey = keyof typeof schema.switches
type Appearance = Record<RangeKey, number> & Record<SwitchKey, boolean>
export type Theme = 'dark' | 'light' | 'system'
export type Language = 'zh-CN' | 'en'
type DesktopFlag = 'closeToTray' | 'confirmExit' | 'checkUpdatesOnStart' | 'includePrereleases'
export interface Preferences extends Record<DesktopFlag, boolean> { theme: Theme, language: Language, appearance: Appearance }
export type Change = [DesktopFlag, boolean] | ['theme', Theme] | ['language', Language] | [RangeKey, number] | [SwitchKey, boolean] | ['appearance', 'default']

declare global {
  interface Window {
    // 失败不能转而写入浏览器存储；null 表示调用被拒绝。
    readonly ssmt4Preferences?: {
      readonly read: () => Promise<Preferences | IpcFailure | null>
      readonly set: (...change: Change) => Promise<Preferences | IpcFailure | null>
      // 读取和修改只返回是否已配置，不会把令牌回传到页面。
      readonly githubToken: (token?: string | null) => Promise<boolean | IpcFailure | null>
      // null 结束临时预览，由宿主使用最后成功写入的标题栏高度。
      readonly previewTitlebarHeight: (height: number | null) => void
    }
  }
}

const appearanceKey = 'ssmt4.appearance'
// 旧版仅保存主题与语言，其余字段从跨进程共用的默认配置补齐。
export const defaults: Preferences = {
  theme: 'dark', language: 'zh-CN', closeToTray: false, confirmExit: false, checkUpdatesOnStart: false,
  includePrereleases: false,
  appearance: appearanceSnapshot(null) as Appearance,
}

// 预览、保存和回退共用同样的合并规则。恢复默认只影响外观表单。
export function applyChange(values: Preferences, change?: Change): Preferences {
  if (!change) return values
  const [key, value] = change
  if (key === 'appearance') return { ...values, appearance: defaults.appearance }
  if (key === 'theme' || key === 'language' || key === 'closeToTray' || key === 'confirmExit' || key === 'checkUpdatesOnStart' || key === 'includePrereleases') {
    return { ...values, [key]: value }
  }
  return { ...values, appearance: { ...values.appearance, [key]: value } }
}

function readAppearance(storage: Storage): Appearance {
  const text = storage.getItem(appearanceKey)
  try {
    const appearance = appearanceSnapshot(text ? JSON.parse(text) : null) as Appearance
    pollRecovered('preferences_read', { phase: 'appearance' })
    return appearance
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw error
    // 损坏的外观 JSON 只影响这一组，保留原始字节和其他偏好。
    handledFailure('preferences_read', error, { notice: 'settings.preferences.readFailed', phase: 'appearance', polling: true })
    return defaults.appearance
  }
}

function browserPreferences(change?: Change): Preferences | null {
  if (change?.[0] === 'closeToTray' || change?.[0] === 'confirmExit' || change?.[0] === 'checkUpdatesOnStart' || change?.[0] === 'includePrereleases') return null
  const storage = window.localStorage
  const theme = storage.getItem('ssmt4.theme')
  const values = applyChange({
    closeToTray: false, confirmExit: false, checkUpdatesOnStart: false, includePrereleases: false,
    theme: theme === 'light' || theme === 'system' ? theme : 'dark',
    language: storage.getItem('ssmt4.language') === 'en' ? 'en' : 'zh-CN',
    appearance: readAppearance(storage),
  }, change)
  if (!change) return values
  const [key, value] = change
  // 沿用旧版主题与语言的独立键。整组外观仅需一次存储操作即可写入或重置。
  if (key === 'theme' || key === 'language') storage.setItem(`ssmt4.${key}`, value)
  else if (key === 'appearance') storage.removeItem(appearanceKey)
  else {
    const snapshot = JSON.stringify(values.appearance)
    storage.setItem(appearanceKey, snapshot)
  }
  return values
}

export async function accessPreferences(change?: Change) {
  const bridge = window.ssmt4Preferences
  if (bridge) {
    // 回执包含锁内读到的整份快照，其他实例已保存的字段也会更新到页面。
    const values = change ? await bridge.set(...change) : await bridge.read()
    if (values && 'error' in values) throw values
    return values
  }
  // 同源标签页先取得锁再读取最新值，修改不同滑块时不会互相覆盖。
  if (change && navigator.locks) return navigator.locks.request('ssmt4.preferences', () => browserPreferences(change))
  return browserPreferences(change)
}
