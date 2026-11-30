import { translate } from '../../locales/translate.mjs'
import { diagnosticSuffix } from '../diagnostics.ts'
import type { Language } from '../preferences'

export function uiText(language: Language, key: string, params?: Record<string, string | number>) {
  // 跨组件的失败状态可能仍带诊断号；编号和未知的原始诊断不参与翻译。
  const suffix = key.includes(' [诊断 ') ? diagnosticSuffix.exec(key) : null
  if (!suffix) return translate(language, key, params)
  return translate(language, key.slice(0, suffix.index), params) + suffix[0]
}
