import { uiText } from '@/shared/ui-text'
import { usePreferencesStore } from '@/stores/preferences'

export type UiTranslator = (key: string, params?: Record<string, string | number>) => string

// 在调用时读取当前偏好，常驻通知无需重新挂载就能使用新语言。
export function useUiText(): UiTranslator {
  const preferences = usePreferencesStore()
  return (key, params) => uiText(preferences.values.language, key, params)
}
