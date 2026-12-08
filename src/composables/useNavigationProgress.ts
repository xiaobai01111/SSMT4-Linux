import { computed, onMounted, onScopeDispose, ref, watch } from 'vue'
import type { Router } from 'vue-router'
import { createNavigationProgress, type NavigationProgressController, type NavigationProgressState } from '@/features/navigation/progress'

const STATE_KEY = 'ssmt4-navigation-progress'
const CONTROLLER_KEY = 'ssmt4-navigation-controller'

function initialProgressState(): NavigationProgressState {
  return { active: false, visible: false, finishing: false, progress: 0 }
}

function getNavigationChannel() {
  // 独立组件测试直接调用 createApp 时没有 Nuxt useState，退回局部通道而不中断挂载。
  if (typeof useState !== 'function') {
    const state = ref<NavigationProgressState>(initialProgressState())
    const controller = ref<NavigationProgressController>(createNavigationProgress(next => { state.value = next }))
    return { state, controller }
  }
  const state = useState<NavigationProgressState>(STATE_KEY, initialProgressState)
  // 同一应用实例共享同一个进度控制器，跨挂载与测试隔离。
  const controller = useState<NavigationProgressController>(CONTROLLER_KEY, () =>
    createNavigationProgress(next => { state.value = next }))
  return { state, controller }
}

// 管理单个可替换的进度令牌，统一封装页面读取与路由导航的令牌释放。
function useProgressSlot() {
  const { controller } = getNavigationChannel()
  let release: (() => void) | undefined
  function clear() {
    const done = release
    release = undefined
    done?.()
  }
  function hold() {
    if (!release) release = controller.value.begin()
  }
  function replace() {
    clear()
    release = controller.value.begin()
  }
  return { clear, hold, replace, reset: () => controller.value.reset() }
}

/** 读取全局路由与首屏加载进度状态，供顶部进度条组件绑定展示。 */
export function useNavigationProgress() {
  const { state, controller } = getNavigationChannel()
  return {
    state: computed(() => state.value),
    begin: () => controller.value.begin(),
    reset: () => controller.value.reset(),
  }
}

/**
 * 监听当前页面首次挂载期间的异步读取状态并联动顶部进度条。
 * 仅覆盖首次就绪过程，后续手动刷新或后台轮询不会再次触发路由进度条。
 */
export function useInitialPageLoad(pending: () => boolean) {
  const slot = useProgressSlot()
  let started = false
  let settled = false

  function complete() {
    settled = true
    stop()
    slot.clear()
  }

  const stop = watch(pending, isPending => {
    if (settled) return
    if (isPending) {
      started = true
      slot.hold()
    } else if (started) {
      complete()
    }
  }, { immediate: true, flush: 'sync' })

  // 等待当前组件其余 onMounted 钩子同步发起首屏请求后再判定是否无异步读取。
  onMounted(() => queueMicrotask(() => { if (!started) complete() }))
  onScopeDispose(complete)
}

/** 将 Vue Router 导航生命周期接入全局顶部进度条，并在导航收尾后释放令牌。 */
export function attachRouterProgress(router: Router) {
  const slot = useProgressSlot()
  const stopBefore = router.beforeEach((to, from) => {
    if (to.fullPath !== from.fullPath) slot.replace()
  })
  // 延后到微任务释放，确保目标页面在挂载时开启的首屏 IPC 令牌可无缝衔接。
  const stopAfter = router.afterEach(() => queueMicrotask(slot.clear))
  const stopError = router.onError(slot.clear)

  onScopeDispose(() => {
    stopBefore()
    stopAfter()
    stopError()
    slot.clear()
    slot.reset()
  })
}
