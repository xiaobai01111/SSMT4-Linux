/** 导航与首屏加载进度状态快照。 */
export interface NavigationProgressState {
  active: boolean
  visible: boolean
  finishing: boolean
  progress: number
}

/** 进度调度器使用的定时器接口，便于测试注入虚拟时钟。 */
export interface NavigationClock {
  now: () => number
  setTimeout: (callback: () => void, ms: number) => ReturnType<typeof setTimeout>
  clearTimeout: (handle: ReturnType<typeof setTimeout>) => void
  setInterval: (callback: () => void, ms: number) => ReturnType<typeof setInterval>
  clearInterval: (handle: ReturnType<typeof setInterval>) => void
}

/** 导航加载进度控制器接口。 */
export interface NavigationProgressController {
  begin: () => () => void
  reset: () => void
}

/** 瞬时切换防闪烁阈值（毫秒）：低于该时长不展示进度条。 */
export const PROGRESS_SHOW_DELAY_MS = 100
/** 进度条展示后的最短保留时长（毫秒），避免一帧闪过。 */
export const PROGRESS_MIN_VISIBLE_MS = 200
/** 完成态推进到 100% 后的淡出时长（毫秒）。 */
export const PROGRESS_FINISH_FADE_MS = 220
/** 等待期间缓慢递增的步进间隔（毫秒）。 */
export const PROGRESS_TRICKLE_INTERVAL_MS = 180

const INITIAL_PROGRESS = 18
const MAX_PENDING_PROGRESS = 90
const COMPLETE_PROGRESS = 100
const REMAINING_STEP_RATIO = 0.22
const MIN_STEP_INCREMENT = 1.5

const defaultClock: NavigationClock = {
  now: () => Date.now(),
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: handle => globalThis.clearTimeout(handle),
  setInterval: (callback, ms) => globalThis.setInterval(callback, ms),
  clearInterval: handle => globalThis.clearInterval(handle),
}

/**
 * 计算下一次渐进进度值，在就绪前始终停留在 90% 以内，避免提前假报完成。
 */
export function nextPendingProgress(current: number): number {
  if (current >= MAX_PENDING_PROGRESS) return MAX_PENDING_PROGRESS
  const remaining = MAX_PENDING_PROGRESS - current
  const delta = Math.max(MIN_STEP_INCREMENT, remaining * REMAINING_STEP_RATIO)
  return Math.min(MAX_PENDING_PROGRESS, Math.round((current + delta) * 10) / 10)
}

/**
 * 创建防闪烁、支持并发令牌的页面加载进度控制器。
 * 多个异步分块或首屏 IPC 共用同一进度条，直到全部令牌释放才完成收尾。
 */
export function createNavigationProgress(
  onUpdate: (state: NavigationProgressState) => void,
  clock: NavigationClock = defaultClock,
): NavigationProgressController {
  const activeTokens = new Set<number>()
  let nextToken = 1
  let visible = false
  let finishing = false
  let progress = 0
  let shownAt = 0
  let showTimer: ReturnType<typeof setTimeout> | undefined
  let finishTimer: ReturnType<typeof setTimeout> | undefined
  let hideTimer: ReturnType<typeof setTimeout> | undefined
  let trickleTimer: ReturnType<typeof setInterval> | undefined

  function publish() {
    onUpdate({ active: activeTokens.size > 0, visible, finishing, progress })
  }

  function clearScheduledTimers() {
    if (showTimer !== undefined) clock.clearTimeout(showTimer)
    if (finishTimer !== undefined) clock.clearTimeout(finishTimer)
    if (hideTimer !== undefined) clock.clearTimeout(hideTimer)
    if (trickleTimer !== undefined) clock.clearInterval(trickleTimer)
    showTimer = undefined
    finishTimer = undefined
    hideTimer = undefined
    trickleTimer = undefined
  }

  function startTrickle() {
    // 已有步进定时器在运行时不重复创建，避免多令牌并发加速。
    if (trickleTimer !== undefined) return
    trickleTimer = clock.setInterval(() => {
      progress = nextPendingProgress(progress)
      publish()
    }, PROGRESS_TRICKLE_INTERVAL_MS)
  }

  function revealBar() {
    // 防闪烁延迟结束时若全部任务已结束，保持隐藏而不短暂闪出。
    showTimer = undefined
    if (activeTokens.size === 0) return
    visible = true
    finishing = false
    shownAt = clock.now()
    progress = Math.max(progress, INITIAL_PROGRESS)
    startTrickle()
    publish()
  }

  function finalizeBar() {
    // 若在最短可见等待期内又有新导航开始，中止本次收尾流程。
    finishTimer = undefined
    if (activeTokens.size > 0) return
    finishing = true
    progress = COMPLETE_PROGRESS
    publish()
    hideTimer = clock.setTimeout(() => {
      hideTimer = undefined
      if (activeTokens.size > 0) return
      visible = false
      finishing = false
      progress = 0
      publish()
    }, PROGRESS_FINISH_FADE_MS)
  }

  function settleIdle() {
    // 全部令牌释放后立刻停止待显与步进定时器，再按可见状态决定是否收尾淡出。
    if (showTimer !== undefined) {
      clock.clearTimeout(showTimer)
      showTimer = undefined
    }
    if (trickleTimer !== undefined) {
      clock.clearInterval(trickleTimer)
      trickleTimer = undefined
    }
    if (!visible) {
      progress = 0
      finishing = false
      publish()
      return
    }
    // 进度条一旦展示过，补足最短可见时间后再推进至 100% 淡出。
    const elapsed = clock.now() - shownAt
    const waitMs = Math.max(0, PROGRESS_MIN_VISIBLE_MS - elapsed)
    if (waitMs === 0) finalizeBar()
    else finishTimer = clock.setTimeout(finalizeBar, waitMs)
  }

  function begin() {
    // 为每次导航或首屏读取分配独立令牌，避免旧请求回调误关新任务。
    const token = nextToken++
    activeTokens.add(token)
    if (finishTimer !== undefined) {
      clock.clearTimeout(finishTimer)
      finishTimer = undefined
    }
    if (hideTimer !== undefined) {
      clock.clearTimeout(hideTimer)
      hideTimer = undefined
    }
    if (visible) {
      // 淡出期间有新请求到来时无缝续接当前进度条，不重新闪烁。
      finishing = false
      progress = Math.min(MAX_PENDING_PROGRESS, Math.max(progress, INITIAL_PROGRESS))
      startTrickle()
    } else if (showTimer === undefined) {
      showTimer = clock.setTimeout(revealBar, PROGRESS_SHOW_DELAY_MS)
    }
    publish()

    return () => {
      if (!activeTokens.delete(token)) return
      if (activeTokens.size === 0) settleIdle()
      else publish()
    }
  }

  function reset() {
    activeTokens.clear()
    clearScheduledTimers()
    visible = false
    finishing = false
    progress = 0
    shownAt = 0
    publish()
  }

  return { begin, reset }
}
