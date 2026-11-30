import schema from './appearance.json' with { type: 'json' }

// 同一份范围和默认值也随页面打包，并在编译时嵌入 Rust 配置助手。
export const { ranges, switches } = schema
export const appearanceKeys = [...Object.keys(ranges), ...Object.keys(switches)]

export function validAppearanceValue(key, value) {
  if (typeof key !== 'string') return false
  if (Object.hasOwn(switches, key)) return typeof value === 'boolean'
  if (!Object.hasOwn(ranges, key)) return false
  const { min, max } = ranges[key]
  return Number.isInteger(value) && value >= min && value <= max
}

// 逐项补齐旧配置，单个字段无效时仍保留其余合法的选择。
export function appearanceSnapshot(stored) {
  return Object.fromEntries(appearanceKeys.map(key => {
    const value = stored?.[key]
    const fallback = ranges[key]?.default ?? switches[key]
    return [key, validAppearanceValue(key, value) ? value : fallback]
  }))
}
