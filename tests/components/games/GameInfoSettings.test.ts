import { expect, test, vi } from 'vitest'
import { h, nextTick, reactive } from 'vue'
import GameInfoSettings from '../../../src/components/games/profile/GameInfoSettings.vue'
import { infoDefaults } from '../../../src/features/games/info'
import { mountSurface } from '../support/mount'
import { button, enter, field, notice, resource, t } from './fixtures'

const imageUrl = 'data:image/png;base64,AA=='
const videoUrl = 'data:video/webm;base64,AA=='

async function mountInfo(withArtwork = false) {
  const game = { ...resource(), hasBackground: withArtwork, backgroundPath: withArtwork ? '/catalog/background.png' : '', iconPath: '/catalog/icon.png' }
  const info = reactive(infoDefaults(game.id, game.name))
  // 挂起登记图片请求，让读取中和未配置两种状态可单独观察。
  const artwork = Promise.withResolvers<string>()
  const { root } = await mountSurface({ render: () => h(GameInfoSettings, {
    modelValue: info, game, installLabel: 'game.info.installedVersion', installText: '2.1.0',
  }) }, {
    globals: { ssmt4Desktop: withArtwork ? { gameResources: { artwork: () => artwork.promise } } : undefined },
  })
  return { root, info, artwork }
}

test('编辑名称与外观路径，复位后显示登记资源而不写入继承值', async () => {
  const { root, info, artwork } = await mountInfo(true)
  // 加载指示应保留到宿主返回资源，而不是误报无背景。
  expect(root.querySelector('figure [role="status"]')?.textContent).toBe(t('game.common.loading'))
  artwork.resolve(imageUrl)
  await vi.waitFor(() => expect(root.querySelector('figure img')?.getAttribute('src')).toBe(imageUrl))
  expect(root.textContent).toContain('2.1.0')
  // 默认值由资源登记提供；重置必须删除覆盖，而不是复制登记绝对路径。
  const icon = field<HTMLInputElement>(root, 'game.info.iconPath')
  const cover = field<HTMLInputElement>(root, 'game.info.coverPath')
  expect(icon.value).toBe('/catalog/icon.png')
  expect(cover.value).toBe('/catalog/background.png')
  await enter(field(root, 'game.info.configName'), 'profile-export')
  await enter(field(root, 'game.info.displayName'), 'Atlas Custom')
  await enter(icon, '/custom/icon.webp')
  await enter(cover, '/custom/cover.webp')
  expect(info).toMatchObject({ configName: 'profile-export', displayName: 'Atlas Custom', icon: icon.value, cover: cover.value })
  button(root, 'game.info.resetIcon').click()
  button(root, 'game.info.resetCover').click()
  await nextTick()
  expect(info).toMatchObject({ icon: '', cover: '' })
  expect(icon.value).toBe('/catalog/icon.png')
  expect(cover.value).toBe('/catalog/background.png')
  expect(root.textContent).toContain(t('game.info.coverUsesBackground'))
})

test('无效路径离开焦点才提示；视频解码失败后可恢复默认背景', async () => {
  const { root, info } = await mountInfo()
  expect(root.textContent).toContain(t('game.info.emptyBackground'))
  // 只在用户离开正在编辑的路径后验证，避免每次按键都触发告警。
  const path = field<HTMLInputElement>(root, 'game.info.imagePath')
  path.focus()
  await enter(path, 'partial/path.png')
  expect(path.hasAttribute('aria-invalid')).toBe(false)
  path.blur()
  const alert = await notice(t('game.info.invalidPath'))
  // 持久错误与具体字段建立可访问性关联，而非只显示无来源的提示。
  expect(path.getAttribute('aria-invalid')).toBe('true')
  expect(document.getElementById(path.getAttribute('aria-describedby')!)).toBe(alert.querySelector('p'))

  await enter(path, imageUrl)
  expect(root.querySelector('figure img')?.getAttribute('src')).toBe(imageUrl)
  // 视频类型有独立路径，切换不能把旧图地址当作视频源。
  await enter(field(root, 'game.info.backgroundType'), 'video')
  await enter(field(root, 'game.info.fit'), 'contain')
  await enter(field(root, 'game.info.videoPath'), videoUrl)
  field<HTMLInputElement>(root, 'game.info.loop').click()
  field<HTMLInputElement>(root, 'game.info.mute').click()
  await nextTick()
  const video = root.querySelector('figure video')!
  // 直接检查媒体 DOM 属性，验证草稿值确实控制播放和布局。
  expect(video.getAttribute('src')).toBe(videoUrl)
  expect(video.style.objectFit).toBe('contain')
  expect(video.loop).toBe(false)
  expect(video.muted).toBe(false)

  // 解码失败与非法路径是不同错误；重置来源不应重置播放偏好。
  video.dispatchEvent(new Event('error'))
  await notice(t('game.info.mediaFailed'))
  expect(root.querySelector('figure video')).toBeNull()
  button(root, 'game.info.resetBackground').click()
  await nextTick()
  expect(info).toMatchObject({ backgroundType: 'image', image: '', video: '', fit: 'contain', loop: false, muted: false })
  expect(root.textContent).toContain(t('game.info.emptyBackground'))
})
