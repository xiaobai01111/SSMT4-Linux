import baseEnglish from './en.json' with { type: 'json' }
import baseChinese from './zh-CN.json' with { type: 'json' }
import environmentEn from './onboarding/environment.en.json' with { type: 'json' }
import environmentZh from './onboarding/environment.zh-CN.json' with { type: 'json' }
import runtimeEn from './onboarding/runtime.en.json' with { type: 'json' }
import runtimeZh from './onboarding/runtime.zh-CN.json' with { type: 'json' }

// 按页维护的向导词条与其他界面文字使用同一个翻译入口。
const english = { ...baseEnglish, ...environmentEn, ...runtimeEn }
const chinese = { ...baseChinese, ...environmentZh, ...runtimeZh }

/** @param {string} key */
export function hasMessage(key) {
  return Object.hasOwn(chinese, key)
}

/** @type {(locale: string, key: string, params?: Record<string, string | number>) => string} */
export const translate = (locale, key, params) => {
  const localized = locale === 'en' && Object.hasOwn(english, key) ? english[key] : undefined
  const text = localized ?? (hasMessage(key) ? chinese[key] : undefined)
  if (!params || text === undefined) return text ?? key
  return text.replace(/\{([a-zA-Z]\w*)\}/g, (token, name) => Object.hasOwn(params, name) ? String(params[name]) : token)
}

// 在打开沙盒窗口时只传入该窗口需要的模板，不传整份语言包。
/** @type {(locale: string, prefix: string) => Record<string, string>} */
export const messagesFor = (locale, prefix) => {
  const messages = {}
  for (const key of Object.keys(chinese)) {
    if (key.startsWith(prefix)) messages[key] = translate(locale, key)
  }
  return messages
}
