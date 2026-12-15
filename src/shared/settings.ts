import { appearanceKeys, appearanceSnapshot, validAppearanceValue, type Appearance } from './appearance.ts'
import limits from './limits.ts'

// 页面和桌面快照共用同一份可写键。渲染器不能通过偏好入口调用其他助手动作。
const flags = ['closeToTray', 'confirmExit', 'checkUpdatesOnStart', 'includePrereleases'] as const
export type DesktopFlag = typeof flags[number]
export interface Preferences extends Record<DesktopFlag, boolean> {
  theme: 'dark' | 'light' | 'system'
  language: 'zh-CN' | 'en'
  appearance: Appearance
}

export function desktopFlag(key: unknown): key is DesktopFlag {
  return flags.some(flag => flag === key)
}

// 单项保存也使用完整快照的字段类型，不能通过字符串含义隐式切换布尔值。
export function preferenceField(key: unknown, value: unknown) {
  if (desktopFlag(key)) return typeof value === 'boolean'
  if (key === 'appearance') return value === 'default'
  if (key === 'theme') return value === 'light' || value === 'dark' || value === 'system'
  if (key === 'language') return value === 'zh-CN' || value === 'en'
  return validAppearanceValue(key, value)
}

// 助手版本不匹配时拒绝缺项；额外字段不进入页面的偏好快照。
export function preferenceSnapshot(values: Preferences): Preferences {
  const { theme, language, appearance } = values
  if (!preferenceField('theme', theme) || !preferenceField('language', language)
      || !flags.every(key => preferenceField(key, values[key]))
      || !appearanceKeys.every(key => validAppearanceValue(key, appearance?.[key]))) {
    throw new Error('配置助手返回了无法显示的界面偏好')
  }
  const switches = Object.fromEntries(flags.map(key => [key, values[key]])) as Record<DesktopFlag, boolean>
  return { ...switches, theme, language, appearance: appearanceSnapshot(appearance) }
}

// 直接从表单使用的范围表推导数字键，避免为读、写、渲染分别枚举。
export type DownloadLimits = Record<keyof typeof limits.ranges, number> & { globalBytesPerSecond: string, proxy: string }
const integers = Object.keys(limits.ranges)
const fields = [...integers, 'globalBytesPerSecond', 'proxy']
export const settingsBytes = 4096

// 只检查正文形状和传输精度，带宽始终使用十进制文本。实际配额与代理规则由 Rust 核验。
export function downloadSnapshot(value: unknown): value is DownloadLimits {
  if (!value || Object.getPrototypeOf(value) !== Object.prototype || Reflect.ownKeys(value).length !== fields.length) return false
  const record = value as Record<string, unknown>
  const { globalBytesPerSecond: rate, proxy } = record
  return fields.every(key => Object.hasOwn(record, key)) && integers.every(key => Number.isSafeInteger(record[key]))
    && typeof rate === 'string' && /^(0|[1-9][0-9]{0,19})$/.test(rate) && BigInt(rate) <= BigInt(limits.globalBytesPerSecond.max)
    && typeof proxy === 'string' && proxy.length <= settingsBytes
}
