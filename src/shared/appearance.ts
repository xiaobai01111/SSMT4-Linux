import type { NumericRange } from './limits.ts'
import { config } from './toml.ts'

interface AppearanceRules {
  ranges: Record<'contentOpacity' | 'contentBlur' | 'titlebarHeight', NumericRange>
  switches: { showLinks: boolean }
}

// 同一份范围和默认值也随页面打包，并在编译时嵌入 Rust 配置助手。
export const { ranges, switches } = config<AppearanceRules>('src/shared/appearance.toml')
export type RangeKey = keyof typeof ranges
export type SwitchKey = keyof typeof switches
export type Appearance = Record<RangeKey, number> & Record<SwitchKey, boolean>
export const appearanceKeys = Object.keys({ ...ranges, ...switches }) as (keyof Appearance)[]

function isRange(key: string): key is RangeKey {
  return Object.hasOwn(ranges, key)
}

// 外部输入不能仅靠属性名转换命中范围表或继承属性。
export function validAppearanceValue(key: unknown, value: unknown) {
  if (typeof key !== 'string') return false
  if (Object.hasOwn(switches, key)) return typeof value === 'boolean'
  if (!isRange(key) || typeof value !== 'number') return false
  const { min, max } = ranges[key]
  return Number.isInteger(value) && value >= min && value <= max
}

// 逐项补齐旧配置，单个字段无效时仍保留其余合法的选择。
export function appearanceSnapshot(stored: unknown): Appearance {
  const fields = stored && typeof stored === 'object' ? stored as Record<string, unknown> : {}
  return Object.fromEntries(appearanceKeys.map(key => {
    const value = fields[key]
    const fallback = isRange(key) ? ranges[key].default : switches[key]
    return [key, validAppearanceValue(key, value) ? value : fallback]
  })) as Appearance
}
