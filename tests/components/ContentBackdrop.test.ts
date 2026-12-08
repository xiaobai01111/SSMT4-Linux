import { expect, onTestFinished, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import ContentBackdrop from '@/components/layout/ContentBackdrop.vue'
import type { GameBackground } from '@/features/games/info'
import { mountSurface } from './support/mount'

function backdrop(source: string | null = null) {
  // 模拟父级切换工作区和打开编辑器，保留子组件的实际监听顺序。
  const registered = ref(source), custom = ref<GameBackground>(), paused = ref(false)
  const component = () => h(ContentBackdrop, { source: registered.value, custom: custom.value, videoPaused: paused.value })
  return { component, registered, custom, paused }
}

test('切换游戏时迟到的图片不能覆盖新壁纸；解码失败会回退', async () => {
  const old = Promise.withResolvers<void>()
  // 仅控制媒体设备边界；图片状态仍由实际组件在解码完成后提交到 DOM。
  const decode = vi.spyOn(HTMLImageElement.prototype, 'decode').mockImplementation(function (this: HTMLImageElement) {
    const path = new URL(this.src).pathname
    if (path.endsWith('/old.png')) return old.promise
    if (path.endsWith('/broken.png')) return Promise.reject(new Error('无法解码'))
    return Promise.resolve()
  })
  onTestFinished(() => decode.mockRestore())
  const surface = backdrop('/old.png')
  // 首份壁纸仍在解码时提交新图，观察新图已出现在 DOM 再释放旧图。
  const { root } = await mountSurface(surface.component)
  surface.custom.value = { url: '/new.png', type: 'image', fit: 'contain', loop: false, muted: true }
  await vi.waitFor(() => expect(root.querySelector<HTMLImageElement>('img[src="/new.png"]')?.style.objectFit).toBe('contain'))
  old.resolve()
  await old.promise
  await nextTick()
  expect(root.querySelector('img[src="/old.png"]')).toBeNull()

  // 无效自定义图回退到游戏路径，游戏登记图片也无法读取时才回退到应用底图。
  surface.registered.value = '/broken.png'
  surface.custom.value = { ...surface.custom.value, url: '/broken.png' }
  await vi.waitFor(() => expect(root.querySelector('img[src="./index.png"]')).not.toBeNull())
})

test('视频在真实播放事件前保留底图，编辑时暂停并在退出后恢复', async () => {
  const play = vi.spyOn(HTMLVideoElement.prototype, 'play').mockResolvedValue(undefined)
  const pause = vi.spyOn(HTMLVideoElement.prototype, 'pause').mockImplementation(() => {})
  const decode = vi.spyOn(HTMLImageElement.prototype, 'decode').mockResolvedValue(undefined)
  onTestFinished(() => { play.mockRestore(); pause.mockRestore(); decode.mockRestore() })
  // 视频是覆盖层；始终准备一张真实组件渲染出的游戏底图。
  const surface = backdrop('/game.png')
  const { root } = await mountSurface(surface.component)
  await vi.waitFor(() => expect(root.querySelector('img[src="/game.png"]')).not.toBeNull())
  // 播放请求成功不是首帧已经可见，错误也应撤销就绪标记。
  surface.custom.value = { url: '/intro.webm', type: 'video', fit: 'fill', loop: true, muted: true }
  await nextTick()
  const video = root.querySelector('video')!
  expect(video.classList.contains('video-ready')).toBe(false)
  expect(video.style.objectFit).toBe('fill')
  video.dispatchEvent(new Event('playing'))
  await nextTick()
  expect(video.classList.contains('video-ready')).toBe(true)
  // 打开设置只能暂停当前视频，不替换视频元素或丢失其播放位置。
  surface.paused.value = true
  await nextTick()
  expect(pause.mock.instances).toContain(video)
  const prior = play.mock.calls.length
  surface.paused.value = false
  await nextTick()
  expect(play.mock.calls).toHaveLength(prior + 1)
  video.dispatchEvent(new Event('error'))
  await nextTick()
  expect(video.classList.contains('video-ready')).toBe(false)
  expect(root.querySelector('img[src="/game.png"]')).not.toBeNull()
})

test('同窗口重新挂载已解码壁纸时首帧直接呈现，不再重新解码或闪出纯色底', async () => {
  const decode = vi.spyOn(HTMLImageElement.prototype, 'decode').mockResolvedValue(undefined)
  onTestFinished(() => decode.mockRestore())

  const visible = ref(true)
  const component = () => visible.value ? h(ContentBackdrop, { source: '/cached.png' }) : null
  const { root } = await mountSurface(component)

  await vi.waitFor(() => expect(root.querySelector('img[src="/cached.png"]')).not.toBeNull())
  expect(decode).toHaveBeenCalledTimes(1)

  // 模拟切换路由离开再回到原页面，同窗口内复用已解码记录。
  visible.value = false
  await nextTick()
  expect(root.querySelector('img')).toBeNull()

  visible.value = true
  await nextTick()
  expect(root.querySelector('img[src="/cached.png"]')).not.toBeNull()
  expect(decode).toHaveBeenCalledTimes(1)
})
