import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { PROGRESS_FINISH_FADE_MS, PROGRESS_MIN_VISIBLE_MS, PROGRESS_SHOW_DELAY_MS } from '@/features/navigation/progress'
import { mountSurface } from './support/mount'

test('慢速首屏 IPC 在阈值前不提前闪现骨架，超时后展示进度条与延迟内联骨架，完成后平滑收尾', async () => {
  vi.useFakeTimers()
  onTestFinished(() => { vi.useRealTimers() })

  // 用未决 Promise 精确控制慢速系统探测 IPC 的完成时刻。
  const pendingSystem = Promise.withResolvers<{ kernel: string, arch: string, memory: number }>()
  const systemInfo = vi.fn(() => pendingSystem.promise)
  const { root, router } = await mountSurface(App, {
    path: '/settings?section=appearance',
    globals: { ssmt4Desktop: { systemInfo } },
  })

  // 初始静态设置页不需要等待异步 IPC，不展示进度条。
  expect(root.querySelector('[role="progressbar"]')).toBeNull()

  const contentBefore = root.querySelector<HTMLElement>('.settings__content')!
  contentBefore.scrollTop = 180

  await router.push('/settings?section=system-info')
  await vi.waitFor(() => expect(systemInfo).toHaveBeenCalledOnce(), { interval: 1 })
  await nextTick()

  // 切换设置子菜单保留外层滚动容器，仅重置滚动条位置。
  expect(root.querySelector('.settings__content')).toBe(contentBefore)
  expect(contentBefore.scrollTop).toBe(0)
  // 刚切入页面尚未超过防闪烁阈值，既不抢先闪现内联骨架，也不提前弹出进度条。
  expect(root.querySelector('.settings-skeleton--inline')).toBeNull()
  expect(root.querySelector('[role="progressbar"]')).toBeNull()

  // 超过防闪烁阈值后，顶部细进度条与内联骨架同步可见。
  await vi.advanceTimersByTimeAsync(Math.max(PROGRESS_SHOW_DELAY_MS, 150) + 20)
  expect(root.querySelector('.settings-skeleton--inline')).not.toBeNull()
  const bar = root.querySelector('[role="progressbar"]')
  expect(bar).not.toBeNull()
  expect(Number(bar!.getAttribute('aria-valuenow'))).toBeGreaterThanOrEqual(18)

  // 数据就绪后立即撤除内联骨架并进入收尾阶段。
  pendingSystem.resolve({ kernel: '6.12.0', arch: 'x64', memory: 16 * 2 ** 30 })
  await pendingSystem.promise
  await nextTick()
  expect(root.querySelector('.settings-skeleton--inline')).toBeNull()

  // 走完最短可见时长与淡出时长后，顶部进度条恢复隐藏。
  await vi.advanceTimersByTimeAsync(PROGRESS_MIN_VISIBLE_MS + PROGRESS_FINISH_FADE_MS + 40)
  expect(root.querySelector('[role="progressbar"]')).toBeNull()
})

test('快速本地 IPC 在防闪烁阈值内完成，全程不闪现内联骨架与进度条', async () => {
  vi.useFakeTimers()
  onTestFinished(() => { vi.useRealTimers() })

  // 模拟本地 50ms 内返回的快速探测，验证不会触发占位与进度条闪现。
  const fastSystem = Promise.withResolvers<{ kernel: string, arch: string, memory: number }>()
  const systemInfo = vi.fn(() => fastSystem.promise)
  const { root, router } = await mountSurface(App, {
    path: '/settings?section=appearance',
    globals: { ssmt4Desktop: { systemInfo } },
  })

  await router.push('/settings?section=system-info')
  await vi.waitFor(() => expect(systemInfo).toHaveBeenCalledOnce(), { interval: 1 })
  // 经过 50ms 仍在阈值之内，骨架屏和顶部进度条均不得提前露面。
  await vi.advanceTimersByTimeAsync(50)
  expect(root.querySelector('.settings-skeleton--inline')).toBeNull()
  expect(root.querySelector('[role="progressbar"]')).toBeNull()

  // 快速返回数据后继续推进时间，确认不会补发延迟显示的骨架或进度条。
  fastSystem.resolve({ kernel: '6.12.0', arch: 'x64', memory: 16 * 2 ** 30 })
  await fastSystem.promise
  await nextTick()
  await vi.advanceTimersByTimeAsync(200)

  expect(root.textContent).toContain('6.12.0')
  expect(root.querySelector('.settings-skeleton--inline')).toBeNull()
  expect(root.querySelector('[role="progressbar"]')).toBeNull()
})

test('未就绪时快速切走页面会立即释放旧页进度令牌，不会卡住进度条', async () => {
  vi.useFakeTimers()
  onTestFinished(() => { vi.useRealTimers() })

  // 构造永不返回的挂起请求，检验切走页面时的令牌自动回收。
  const neverSettles = Promise.withResolvers<never>()
  const systemInfo = vi.fn(() => neverSettles.promise)
  const { root, router } = await mountSurface(App, {
    path: '/settings?section=system-info',
    globals: { ssmt4Desktop: { systemInfo } },
  })

  await vi.waitFor(() => expect(systemInfo).toHaveBeenCalledOnce())
  await vi.advanceTimersByTimeAsync(PROGRESS_SHOW_DELAY_MS + 30)
  expect(root.querySelector('[role="progressbar"]')).not.toBeNull()

  // 离开仍在读取的系统信息页，旧页作用域销毁后立即收尾进度条。
  await router.push('/settings?section=general')
  await nextTick()
  await vi.advanceTimersByTimeAsync(PROGRESS_MIN_VISIBLE_MS + PROGRESS_FINISH_FADE_MS + 40)
  expect(root.querySelector('[role="progressbar"]')).toBeNull()
})

test('整页骨架占位立即提供可访问状态描述，内联模式默认延迟展示以防闪烁', async () => {
  vi.useFakeTimers()
  onTestFinished(() => { vi.useRealTimers() })

  // 整页模式用于长耗时分块加载兜底，挂载即展示可访问状态。
  const full = await mountSurface(SettingsPageSkeleton, { props: { rows: 2 } })
  const status = full.root.querySelector('[role="status"]')
  expect(status?.getAttribute('aria-busy')).toBe('true')
  expect(status?.textContent).toContain('正在加载页面…')
  expect(full.root.querySelectorAll('.settings-skeleton__card')).toHaveLength(2)

  // 内联模式默认延迟 150ms 渲染，防止快速 IPC 闪出占位卡片。
  const inline = await mountSurface(SettingsPageSkeleton, { props: { inline: true, rows: 2 } })
  expect(inline.root.querySelector('.settings-skeleton--inline')).toBeNull()
  await vi.advanceTimersByTimeAsync(150)
  expect(inline.root.querySelector('.settings-skeleton--inline')).not.toBeNull()
  expect(inline.root.querySelectorAll('.settings-skeleton__card')).toHaveLength(2)
})

test('首屏自动读取保留状态语义并启用防闪延迟，用户手动刷新则立即反馈', async () => {
  // 分离首次自动加载与二次手动点击刷新，核对延迟防闪类的精准切换。
  const first = Promise.withResolvers<{ kernel: string, arch: string, memory: number }>()
  const second = Promise.withResolvers<{ kernel: string, arch: string, memory: number }>()
  const systemInfo = vi.fn()
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise)

  const { root } = await mountSurface(App, {
    path: '/settings?section=system-info',
    globals: { ssmt4Desktop: { systemInfo } },
  })

  // 首屏无旧快照期间保留 role=status 语义并挂上延迟显影类。
  await vi.waitFor(() => expect(systemInfo).toHaveBeenCalledTimes(1))
  await nextTick()
  const initialStatus = root.querySelector('.system-info [role="status"]')
  expect(initialStatus).not.toBeNull()
  expect(initialStatus!.classList.contains('initial-loading-hint')).toBe(true)

  first.resolve({ kernel: '6.12.0', arch: 'x64', memory: 16 * 2 ** 30 })
  await first.promise
  await nextTick()

  // 已有数据时点击「重新检测」属于显式操作，应立即展示检测状态，不再延迟隐藏。
  root.querySelector<HTMLButtonElement>('.system-info button.refresh')!.click()
  await vi.waitFor(() => expect(systemInfo).toHaveBeenCalledTimes(2))
  await nextTick()
  const manualStatus = root.querySelector('.system-info [role="status"]')
  expect(manualStatus).not.toBeNull()
  expect(manualStatus!.classList.contains('initial-loading-hint')).toBe(false)

  // 第二次刷新完成后页面更新为最新内核快照。
  second.resolve({ kernel: '6.12.1', arch: 'x64', memory: 16 * 2 ** 30 })
  await second.promise
  await nextTick()
  expect(root.textContent).toContain('6.12.1')
})
