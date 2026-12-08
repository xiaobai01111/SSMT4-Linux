import { createLogger, errorDetails, rendererErrors } from '../diagnostics/logging.ts'
import { publicLogSource } from '../shared/log-fields.ts'

// 只接收会影响页面执行或显示的资源，不把实际加载的地址重复放入原因文本。
function resourceFailure(event: Event) {
  const target = event.target as HTMLElement | null
  if (!target?.tagName) return
  const tag = target.tagName
  if (!['SCRIPT', 'LINK', 'IMG', 'VIDEO', 'AUDIO', 'SOURCE'].includes(tag)) return
  if (tag === 'LINK' && !['stylesheet', 'modulepreload'].includes(target.getAttribute('rel') ?? '')) return
  const file = publicLogSource(target.getAttribute(tag === 'LINK' ? 'href' : 'src'))
  return { ...rendererErrors.resource, phase: tag.toLowerCase(), file, cause: tag + ' 元素加载失败' }
}

function collectWindowErrors(log: ReturnType<typeof createLogger>, seen: Set<unknown>) {
  const onError = (event: Event) => {
    if (!(event instanceof ErrorEvent)) {
      const entry = resourceFailure(event)
      if (entry) void log.error(entry)
      return
    }
    event.preventDefault()
    if (seen.has(event.error)) return
    void log.error({
      ...rendererErrors.runtime, ...errorDetails(event.error ?? event.message),
      file: publicLogSource(event.filename), line: event.lineno || undefined,
    })
  }
  const onRejection = (event: PromiseRejectionEvent) => {
    // Vue 在开发环境可能重新抛出同一错误。阻止浏览器重复打印原始诊断。
    event.preventDefault()
    if (!seen.has(event.reason)) void log.error({ ...rendererErrors.rejection, ...errorDetails(event.reason) })
  }
  // 元素的资源错误不冒泡，须在捕获阶段订阅；卸载时使用相同的捕获标记。
  const capture = { capture: true }
  window.addEventListener('error', onError, capture)
  window.addEventListener('unhandledrejection', onRejection)
  return () => {
    window.removeEventListener('error', onError, capture)
    window.removeEventListener('unhandledrejection', onRejection)
  }
}

export default defineNuxtPlugin({
  name: 'logging',
  enforce: 'pre',
  setup(nuxtApp) {
    const log = createLogger(window.ssmt4Logging)
    // 去重范围限于当前应用实例，卸载后不保留错误对象。
    const seen = new Set<unknown>()
    function frameworkError(error: unknown, entry: typeof rendererErrors.vue | typeof rendererErrors.app, info?: string) {
      if (seen.has(error) || (error instanceof Error && seen.has(error.cause))) return
      seen.add(error)
      // 同一轮错误在 Nuxt、Vue、浏览器之间转交；下轮重用相同对象仍会报告。
      setTimeout(() => seen.delete(error), 0)
      void log.error({ ...entry, message: info ? entry.message + '（' + info + '）' : entry.message, ...errorDetails(error) })
    }
    // 同一对象经框架回调继续冒泡时，保留最先收集的诊断位置。
    nuxtApp.hook('vue:error', (error, _instance, info) => frameworkError(error, rendererErrors.vue, info))
    nuxtApp.hook('app:error', error => frameworkError(error, rendererErrors.app))
    nuxtApp.vueApp.onUnmount(collectWindowErrors(log, seen))
    // 首次加载及应用启动时恢复深链接不属于用户切换。
    nuxtApp.hook('app:mounted', () => {
      // 只记录已提交的页面切换；名称来自路由表，不读取 URL、参数或历史状态。
      const stop = nuxtApp.$router.afterEach((to, from, failure) => {
        if (failure || typeof to.name !== 'string' || typeof from.name !== 'string' || to.name === from.name) return
        void log.info({ module: 'frontend.router', event: 'navigation', message: `页面导航：${from.name} → ${to.name}` })
      })
      nuxtApp.vueApp.onUnmount(stop)
    })
    return { provide: { log } }
  },
})
