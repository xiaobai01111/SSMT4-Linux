import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import HomeView from '../../../src/views/HomeView.vue'
import { mountSurface } from '../support/mount'
import { button, installed, installStatus, resource, t } from './fixtures'

const registeredBackground = 'data:image/png;base64,QQ=='
const customVideo = 'data:video/webm;base64,Qg=='

test('保存的视频播放时保留背景图，打开设置暂停并在关闭后继续', async () => {
  // happy-dom 不提供媒体解码或播放；测试只替换原生方法并派发收到的媒体事件。
  const play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined)
  const pause = vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => {})
  const game = { ...resource(), hasBackground: true }
  // 首页只从落盘配置取得媒体覆盖，初始资源仍由登记提供。
  const read = vi.fn(async () => ({ value: { info: { backgroundType: 'video', video: customVideo, fit: 'contain' } } }))
  const { root } = await mountSurface(HomeView, { globals: { ssmt4Desktop: {
    homeGames: async () => ({ ids: [game.id], selected: game.id }),
    gameResources: { list: async () => [game], artwork: async () => registeredBackground },
    gameProfiles: { read, session: async () => ({ value: { phase: 'idle' } }) },
    downloads: { gameStatus: async () => ({ value: installStatus({ installed }) }) },
  } } })
  const video = await vi.waitFor(() => {
    const player = root.querySelector<HTMLVideoElement>('.home__backdrop video')
    expect(player?.getAttribute('src')).toBe(customVideo)
    return player!
  })
  expect(video.style.objectFit).toBe('contain')
  // 视频尚未解码时底图仍可显示；视频错误也应回到相同底图。
  expect(video.classList.contains('video-ready')).toBe(false)
  expect([...root.querySelectorAll('.home__backdrop img')].map(el => el.getAttribute('src'))).toContain(registeredBackground)
  video.dispatchEvent(new Event('playing'))
  await nextTick()
  expect(video.classList.contains('video-ready')).toBe(true)
  video.dispatchEvent(new Event('error'))
  await nextTick()
  expect(video.classList.contains('video-ready')).toBe(false)
  expect(play).toHaveBeenCalledOnce()

  // 页面只有设置打开时让出播放权，编辑器预览不替换首页节点。
  button(root, 'game.settings.title').click()
  await vi.waitFor(() => expect(pause).toHaveBeenCalledOnce())
  expect(root.querySelector('#editor-chapter')?.textContent).toBe(t('game.settings.infoTab'))
  // 关闭真实 dialog 才恢复背景视频，不直接改组件播放状态。
  button(root, 'game.common.close').click()
  await vi.waitFor(() => expect(play).toHaveBeenCalledTimes(2))
  expect(root.querySelector('.home__backdrop video')).toBe(video)
})
