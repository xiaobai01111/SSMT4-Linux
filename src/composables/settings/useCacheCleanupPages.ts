import { computed, onScopeDispose, ref, shallowRef, watch, type Ref } from 'vue'
import { cacheExpiryKey, cacheValue, type CacheCleanupPage, type CacheCleanupStatus } from '@/features/storage/cache'
import { useUiText } from '@/composables/useUiText'
import { handledFailure } from '@/diagnostics/operations'

export const cacheCleanupPageSize = 50
type Query = { id: string, offset: number }
// 加载失败时保留前一页，单独记住它的真实游标，重试仍针对用户刚请求的页。
type LoadedPage = CacheCleanupPage & { offset: number }

export function useCacheCleanupPages(status: Readonly<Ref<CacheCleanupStatus>>) {
  const t = useUiText()
  const expanded = ref(false)
  const requested = ref(0)
  const result = shallowRef<LoadedPage>()
  const loading = ref(false)
  const failure = ref('')
  const id = computed(() => status.value.operationId)
  // 当前页满后再观察下一条出现的时刻，使最初为空的 next 可以更新一次。
  const extent = computed(() => Math.min(status.value.processed, requested.value + cacheCleanupPageSize + 1))
  let queued: Query | undefined

  function current(query: Query) {
    // 切换操作或关闭明细时，已经发出的原生查询可以结束，但不应再改变界面。
    return expanded.value && query.id === id.value && query.offset === requested.value
  }

  async function load(query: Query) {
    const bridge = window.ssmt4Desktop?.cache
    if (!bridge || !current(query)) return
    try {
      const page = cacheValue(await bridge.cleanPage(query.id, query.offset))
      // 旧页的迟到回执不改变当前操作或游标；还在同一页的已处理前缀可立即展示。
      if (page.operationId !== query.id) throw new Error('CACHE_CLEANUP_PAGE_OPERATION_MISMATCH')
      if (!current(query)) return
      result.value = { ...page, offset: query.offset }
      failure.value = ''
    } catch (cause) {
      if (current(query)) failure.value = handledFailure('cache_cleanup_page', cause, t(cacheExpiryKey(cause) ?? 'cache.cleanup.pageFailed'))
    }
  }

  async function drain() {
    if (loading.value) return
    loading.value = true
    // 同一时刻只发一问。快速推进的计数只留下最新的后续页请求。
    while (queued) {
      const query = queued
      queued = undefined
      await load(query)
    }
    loading.value = false
  }

  function queuePage() {
    // 等到原生已经处理第一个项目才读取，空批次无需查询一个注定为空的页。
    queued = expanded.value && status.value.processed > 0 ? { id: id.value, offset: requested.value } : undefined
    if (queued) return drain()
  }

  function change(offset: number | null) {
    if (offset !== null) requested.value = offset
  }

  // 新操作使用独立的稳定前缀，观察者刷新前立即丢弃之前的游标。
  watch(id, () => {
    requested.value = 0
    result.value = undefined
    failure.value = ''
  }, { flush: 'sync' })
  watch([expanded, id, requested, extent], queuePage)
  onScopeDispose(() => {
    expanded.value = false
    queued = undefined
  })

  return { expanded, result, loading, failure, change, queuePage }
}
