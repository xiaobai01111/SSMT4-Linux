<script setup lang="ts">
import type { GameBackground } from '@/features/games/info'
import { usePreferencesStore } from '@/stores/preferences'

const MAX_DECODED_CACHE = 32

const preferences = usePreferencesStore()
const props = defineProps<{ source?: string | null, custom?: GameBackground, videoPaused?: boolean }>()
const { baseURL, cdnURL } = useRuntimeConfig().app
const backgroundUrl = `${cdnURL || baseURL}index.png`
// 同窗口内复用已解码的图片地址，切回页面时首帧直接呈现，不再露出纯色底并重播淡入动画。
const decodedUrls = useState<Set<string>>('ssmt4-decoded-backdrops', () => new Set())
const picture = computed(() => props.custom?.type === 'image' ? props.custom : undefined)
const video = computed(() => props.custom?.type === 'video' ? props.custom : undefined)

function initialBackdrop(): { url: string, fit: GameBackground['fit'] } | undefined {
  if (picture.value && decodedUrls.value.has(picture.value.url)) {
    return { url: picture.value.url, fit: picture.value.fit }
  }
  if (props.source === null) return undefined
  const candidate = props.source || backgroundUrl
  return decodedUrls.value.has(candidate) ? { url: candidate, fit: 'cover' } : undefined
}

const initialVisible = initialBackdrop()
const visible = shallowRef<{ url: string, fit: GameBackground['fit'] } | undefined>(initialVisible)
const player = useTemplateRef<HTMLVideoElement>('player')
const videoReady = ref(false)
watch(() => video.value?.url, () => { videoReady.value = false })

watch([player, () => props.videoPaused, () => video.value?.loop], ([element, paused, loop]) => {
  if (!element) return
  // 设置弹窗打开时由预览区独立播放。合上后才开始或继续首页的视频。
  if (paused) element.pause()
  else if (!element.ended || loop) {
    // 媒体错误或播放被拒绝时保留底图，播放请求被暂停打断也可继续。
    void element.play().catch(() => {})
  }
}, { flush: 'post' })

function rememberDecoded(url: string) {
  const cache = decodedUrls.value
  if (cache.has(url)) return
  if (cache.size >= MAX_DECODED_CACHE) {
    const oldest = cache.values().next().value
    if (oldest !== undefined) cache.delete(oldest)
  }
  cache.add(url)
}

async function decoded(url: string) {
  if (decodedUrls.value.has(url)) return url
  const image = new Image()
  image.src = url
  try {
    await image.decode()
    rememberDecoded(url)
    return url
  } catch {
    decodedUrls.value.delete(url)
    return undefined
  }
}

watch([() => props.source, picture], async ([source, custom], _, onCleanup) => {
  // null 表示目录或图片仍在读取。保留当前画面，不提前请求系统背景。
  let active = true
  onCleanup(() => { active = false })
  if (custom) {
    if (visible.value?.url === custom.url && visible.value.fit === custom.fit) return
    const ready = await decoded(custom.url)
    if (!active) return
    if (ready) {
      visible.value = { url: ready, fit: custom.fit }
      return
    }
  }
  if (source === null) return
  const candidate = source || backgroundUrl
  if (visible.value?.url === candidate && visible.value.fit === 'cover') return
  let ready = await decoded(candidate)
  if (!ready && source && active) ready = await decoded(backgroundUrl)
  // 解码结束时可能已经切换到另一款游戏，旧请求不能再发布图片。
  if (active) visible.value = ready ? { url: ready, fit: 'cover' } : undefined
}, { immediate: true })
</script>

<template>
  <div
    class="content-backdrop" aria-hidden="true"
    :style="{ '--content-blur': preferences.appearance.contentBlur + 'px', '--content-opacity': preferences.appearance.contentOpacity / 100 }"
  >
    <Transition name="wallpaper" :appear="!initialVisible">
      <img v-if="visible" :key="visible.url" :src="visible.url" :style="{ objectFit: visible.fit }" alt="" draggable="false" />
    </Transition>
    <!-- 视频开始播放前保留下层图片，加载失败时继续显示底图。 -->
    <video v-if="video" :key="video.url" ref="player" :src="video.url" :style="{ objectFit: video.fit }"
      :class="{ 'video-ready': videoReady }" :loop="video.loop" :muted="video.muted" playsinline preload="metadata"
      @playing="videoReady = true" @error="videoReady = false" />
  </div>
</template>

<style scoped>
.content-backdrop {
  position: absolute;
  inset: 0;
  overflow: hidden;
  background: var(--canvas);
  pointer-events: none;
}

/* 给模糊采样预留边缘。遮罩和滤镜都只覆盖图片，前景始终清晰。 */
.content-backdrop :is(img, video) {
  position: absolute;
  inset: calc(-1 * var(--content-blur));
  inline-size: calc(100% + 2 * var(--content-blur));
  block-size: calc(100% + 2 * var(--content-blur));
  object-position: var(--wallpaper-position, center);
  filter: blur(var(--content-blur));
}

.content-backdrop video { z-index: 2; visibility: hidden; background: var(--canvas); }
.content-backdrop video.video-ready { visibility: visible; }

/* 旧图保持不透明，新图在其上淡入，画面中途不会露出底色。 */
.wallpaper-enter-active { z-index: 1; transition: opacity 360ms ease-in-out; }
.wallpaper-enter-from { opacity: 0; }
.wallpaper-leave-active { animation: hold-frame 360ms; }
@keyframes hold-frame { to { visibility: visible; } }
@media (prefers-reduced-motion: reduce) {
  .wallpaper-enter-active, .wallpaper-leave-active { transition: none; animation: none; }
}

.content-backdrop::after {
  z-index: 3;
  position: absolute;
  inset: 0;
  background: var(--canvas);
  opacity: var(--content-opacity);
  content: '';
}
</style>
