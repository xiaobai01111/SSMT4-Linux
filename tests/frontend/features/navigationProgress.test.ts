import assert from 'node:assert/strict'
import test from 'node:test'
import {
  createNavigationProgress,
  nextPendingProgress,
  type NavigationClock,
  type NavigationProgressState,
  PROGRESS_FINISH_FADE_MS,
  PROGRESS_MIN_VISIBLE_MS,
  PROGRESS_SHOW_DELAY_MS,
  PROGRESS_TRICKLE_INTERVAL_MS,
} from '../../../src/features/navigation/progress.ts'

type TimerHandle = ReturnType<NavigationClock['setTimeout']>
type Timer = { id: TimerHandle, at: number, interval: number | null, callback: () => void }

// 轻量虚拟时钟，用于确定性验证毫秒级防闪烁、渐进与淡出时序。
function createFakeClock() {
  let now = 0
  // 用纯数组保存待触发定时任务，按触发时间排序避免嵌套查找。
  let timers: Timer[] = []

  // 移除指定句柄的待触发任务，供单次定时器取消与到期清理复用。
  function cancel(id: TimerHandle) {
    timers = timers.filter(task => task.id !== id)
  }

  // 每次调度使用独立对象标识句柄，虚拟时钟只按身份取消任务。
  function schedule(callback: () => void, ms: number, interval: number | null) {
    const id = {} as TimerHandle
    timers.push({ id, at: now + ms, interval, callback })
    return id
  }

  // 选取目标时间前最早到期的一条任务，若无到期任务则返回空。
  function nextDue(target: number) {
    const due = timers.filter(task => task.at <= target).sort((a, b) => a.at - b.at)
    return due[0]
  }

  const clock: NavigationClock = {
    now: () => now,
    setTimeout: (callback, ms) => schedule(callback, ms, null),
    clearTimeout: cancel,
    setInterval: (callback, ms) => schedule(callback, ms, ms),
    clearInterval: cancel,
  }

  // 依时间顺序逐条触发到期回调，模拟浏览器真实事件循环。
  function advance(ms: number) {
    const target = now + ms
    let task = nextDue(target)
    while (task) {
      now = task.at
      if (task.interval !== null) task.at += task.interval
      else cancel(task.id)
      task.callback()
      task = nextDue(target)
    }
    now = target
  }

  return { clock, advance, pendingCount: () => timers.length }
}

test('短于防闪烁阈值的瞬时切换不会展示进度条', () => {
  const { clock, advance, pendingCount } = createFakeClock()
  const states: NavigationProgressState[] = []
  const controller = createNavigationProgress(state => states.push(state), clock)

  // 在防闪烁阈值内结束导航，调度器必须直接取消待显定时器。
  const done = controller.begin()
  advance(PROGRESS_SHOW_DELAY_MS - 10)
  done()
  // 重复释放同一令牌必须幂等，不触发异常状态。
  done()
  advance(500)

  // 全程未进入可见态，且没有残留的定时器句柄。
  assert.equal(states.some(state => state.visible), false)
  assert.equal(states.at(-1)?.active, false)
  assert.equal(states.at(-1)?.progress, 0)
  assert.equal(pendingCount(), 0)
})

test('慢加载展示进度条并渐进递增但不超过 90%，结束后遵守最短可见与淡出时长', () => {
  const { clock, advance, pendingCount } = createFakeClock()
  let latest!: NavigationProgressState
  const controller = createNavigationProgress(state => { latest = state }, clock)

  // 到达防闪烁延迟后应展示初始进度，并保持在未完成态。
  const done = controller.begin()
  advance(PROGRESS_SHOW_DELAY_MS)
  assert.equal(latest.visible, true)
  assert.equal(latest.finishing, false)
  assert.equal(latest.progress, 18)

  // 推进多轮步进后仍必须封顶在 90%，未完成前不假报 100%。
  advance(PROGRESS_TRICKLE_INTERVAL_MS * 20)
  assert.equal(latest.progress, 90)
  assert.equal(nextPendingProgress(90), 90)

  // 已超过最短可见时长，释放令牌后应立即推进至 100% 并进入淡出态。
  done()
  assert.equal(latest.active, false)
  assert.equal(latest.visible, true)
  assert.equal(latest.finishing, true)
  assert.equal(latest.progress, 100)

  // 淡出时长结束后归零并彻底清理内部定时器。
  advance(PROGRESS_FINISH_FADE_MS)
  assert.equal(latest.visible, false)
  assert.equal(latest.finishing, false)
  assert.equal(latest.progress, 0)
  assert.equal(pendingCount(), 0)
})

test('刚展示不久便完成时会补足最短可见时长，并在淡出期间支持新导航无缝续接', () => {
  const { clock, advance } = createFakeClock()
  let latest!: NavigationProgressState
  const controller = createNavigationProgress(state => { latest = state }, clock)

  // 展示仅 40ms 后结束首笔导航，需补足最短可见时长避免一帧闪过。
  const first = controller.begin()
  advance(PROGRESS_SHOW_DELAY_MS + 40)
  assert.equal(latest.visible, true)
  first()
  assert.equal(latest.finishing, false)
  advance(PROGRESS_MIN_VISIBLE_MS - 40)
  assert.equal(latest.finishing, true)
  assert.equal(latest.progress, 100)

  // 淡出尚未结束时开启第二次导航，应中止淡出并继续保持可见。
  const second = controller.begin()
  assert.equal(latest.active, true)
  assert.equal(latest.visible, true)
  assert.equal(latest.finishing, false)
  assert.ok(latest.progress <= 90)

  // 并发持有多个令牌时，必须等到全部令牌释放才开始收尾淡出。
  const third = controller.begin()
  second()
  assert.equal(latest.active, true)
  third()
  advance(PROGRESS_MIN_VISIBLE_MS + PROGRESS_FINISH_FADE_MS)
  assert.equal(latest.visible, false)
})

test('reset 会立即清理全部活动令牌与在途定时器', () => {
  const { clock, advance, pendingCount } = createFakeClock()
  let latest!: NavigationProgressState
  const controller = createNavigationProgress(state => { latest = state }, clock)

  // 先让进度条进入可见与周期步进态，再验证 reset 的彻底清理能力。
  controller.begin()
  advance(PROGRESS_SHOW_DELAY_MS)
  assert.equal(latest.visible, true)

  // 作用域销毁触发 reset 时，状态归零且不留任何悬空定时器。
  controller.reset()
  assert.deepEqual(latest, { active: false, visible: false, finishing: false, progress: 0 })
  assert.equal(pendingCount(), 0)
})
