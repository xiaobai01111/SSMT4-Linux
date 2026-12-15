import { registerHooks } from 'node:module'
import type { TestContext } from 'node:test'
import { createPinia } from 'pinia'
import type { ProtonReply } from '../../../src/desktop/bridge.ts'
import type { LogEntry } from '../../../src/diagnostics/logging.ts'
import type { CacheBridge, CacheCleanupStatus, CacheItem, CachePage, CacheSummary } from '../../../src/features/storage/cache.ts'

// 观察通知出口；Pinia、原生回执转换和错误诊断仍走页面实现。
const hook = registerHooks({ resolve(name, context, next) {
  if (name === '@/composables/useUiText') return { url: 'data:text/javascript,' + encodeURIComponent(`import { translate } from ${JSON.stringify(new URL('../../../src/shared/translate.ts', import.meta.url).href)}; export const useUiText = () => (key, params) => translate('zh-CN', key, params)`), shortCircuit: true }
  if (name === '@/features/feedback/notifications') return { url: 'data:text/javascript,export const showNotification = (...args) => window.notices.push(args)', shortCircuit: true }
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
const { useCacheManagementStore } = await import('../../../src/stores/storage/cacheManagement.ts')
export const { useCacheCleanupPages } = await import('../../../src/composables/settings/useCacheCleanupPages.ts')
// 页面模块加载后即恢复解析器，后续测试不受翻译替身影响。
hook.deregister()

// 盘点和清理只模拟场景实际读取的字段，避免默认数据掩盖部分回执的处理。
export type CacheRow = Pick<CacheItem, 'id' | 'count' | 'selectable' | 'state'>
type Snapshots = {
  summary: Partial<CacheSummary>
  page: Pick<CachePage, 'next'> & { items: CacheRow[] }
  cleanStatus: Partial<CacheCleanupStatus>
}
export type CacheResult<K extends keyof CacheBridge> = K extends keyof Snapshots
  ? ProtonReply<Snapshots[K]> : Awaited<ReturnType<CacheBridge[K]>>

// 普通操作立即给出回执，模拟乱序时由用例在指定时刻兑现 Promise。
export type CacheStub = {
  [K in keyof CacheBridge]?: (...args: Parameters<CacheBridge[K]>) => CacheResult<K> | Promise<CacheResult<K>>
}

export const reply = <T>(value: T) => ({ value })

export function windowStore(t: TestContext, cache: CacheStub) {
  // 每个挂载使用独立 Pinia 和窗口模拟，避免前一窗口的选择污染下一轮扫描。
  const diagnostics: LogEntry[] = []
  const notices: [string, string, string][] = []
  const ssmt4Logging: Window['ssmt4Logging'] = { write: async event => { diagnostics.push(event) } }
  const currentRoute = { value: { name: 'settings', query: { section: 'cache-management' } } }
  Object.assign(globalThis, { window: { ssmt4Desktop: { cache }, ssmt4Logging, currentRoute, notices } })
  t.after(() => { Reflect.deleteProperty(globalThis, 'window') })
  return { store: useCacheManagementStore(createPinia()), notices, diagnostics, currentRoute }
}
