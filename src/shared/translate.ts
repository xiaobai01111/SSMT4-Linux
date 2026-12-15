import baseEnglish from '../../locales/en.json' with { type: 'json' }
import baseChinese from '../../locales/zh-CN.json' with { type: 'json' }
import environmentEn from '../../locales/onboarding/environment.en.json' with { type: 'json' }
import environmentZh from '../../locales/onboarding/environment.zh-CN.json' with { type: 'json' }
import runtimeEn from '../../locales/onboarding/runtime.en.json' with { type: 'json' }
import runtimeZh from '../../locales/onboarding/runtime.zh-CN.json' with { type: 'json' }

// 按页维护的向导词条与其他界面文字使用同一个翻译入口。
type Messages = Record<string, string>
const english: Messages = { ...baseEnglish, ...environmentEn, ...runtimeEn }
const chinese: Messages = { ...baseChinese, ...environmentZh, ...runtimeZh }

export function hasMessage(key: string) {
  return Object.hasOwn(chinese, key)
}

// 未登记的键按原文展示，不用对象原型上的同名属性作为译文。
export function translate(locale: string, key: string, params?: Record<string, string | number>) {
  const localized = locale === 'en' && Object.hasOwn(english, key) ? english[key] : undefined
  const text = localized ?? (hasMessage(key) ? chinese[key] : undefined)
  if (!params || text === undefined) return text ?? key
  return text.replace(/\{([a-zA-Z]\w*)\}/g, (token, name: string) => Object.hasOwn(params, name) ? String(params[name]) : token)
}

// 在打开沙盒窗口时只传入该窗口需要的模板，不传整份语言包。
export function messagesFor(locale: string, prefix: string) {
  const messages: Messages = {}
  for (const key of Object.keys(chinese)) {
    if (key.startsWith(prefix)) messages[key] = translate(locale, key)
  }
  return messages
}
