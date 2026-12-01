import { registerHooks } from 'node:module'
import { createPinia } from 'pinia'

// 观察通知出口；Pinia、原生回执转换和错误诊断仍走页面实现。
const hook = registerHooks({ resolve(name, context, next) {
  if (name === '@/composables/useUiText') return { url: 'data:text/javascript,' + encodeURIComponent(`import { translate } from ${JSON.stringify(new URL('../../../locales/translate.mjs', import.meta.url).href)}; export const useUiText = () => (key, params) => translate('zh-CN', key, params)`), shortCircuit: true }
  if (name === '@/features/feedback/notifications') return { url: 'data:text/javascript,export const showNotification = (...args) => window.notices.push(args)', shortCircuit: true }
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
const { useCacheManagementStore } = await import('../../../src/stores/storage/cacheManagement.ts')
export const { useCacheCleanupPages } = await import('../../../src/composables/settings/useCacheCleanupPages.ts')
// 页面模块加载后即恢复解析器，后续测试不受翻译替身影响。
hook.deregister()

export const reply = value => ({ value })

export function windowStore(t, cache, diagnostics = []) {
  // 每个挂载使用独立 Pinia 和窗口模拟，避免前一窗口的选择污染下一轮扫描。
  const logging = { write: async event => { diagnostics.push(event) } }
  const currentRoute = { value: { name: 'settings', query: { section: 'cache-management' } } }
  globalThis.window = { ssmt4Desktop: { cache }, ssmt4Logging: logging, currentRoute, notices: [] }
  t.after(() => { delete globalThis.window })
  return useCacheManagementStore(createPinia())
}
