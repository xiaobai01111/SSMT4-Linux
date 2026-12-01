<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import type { RemoteModImage, RemoteModItem, RemoteModProvider } from '@/features/mods/model'
import { webAddress } from '@/shared/web-address'

// 每次打开独立保存失败来源，目录缩略图和下一次查看不受影响。
interface Description {
  session: number
  item: RemoteModItem
  provider: RemoteModProvider
  unavailable: Set<string>
  images?: RemoteModImage[]
  text?: string
  failed?: boolean
}

const emit = defineEmits<{ openSite: [event: MouseEvent, url: string, name: string] }>()
const t = useUiText()
const id = useId()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const photo = useTemplateRef<HTMLImageElement>('photo')
const description = shallowRef<Description>()
const index = ref(0)
// 相同条目重开也有不同的编号，不能用目录条目的 ID 识别图片事件。
let session = 0

// 大图不能显示时，优先尝试同一张图的缩略图而不是跳过照片。
function availableSource(image: RemoteModImage | undefined, unavailable: Set<string>) {
  // 站点元数据只能提供网页图片地址，不能传入脚本、内嵌文档或本地资源。
  const preview = webAddress(image?.preview)
  if (preview && !unavailable.has(preview)) return preview
  const thumbnail = webAddress(image?.thumbnail)
  return thumbnail && !unavailable.has(thumbnail) ? thumbnail : undefined
}

const gallery = computed(() => {
  const current = description.value
  // 请求结束后才尝试图片，避免有相册时先加载一张不需要的目录封面。
  if (!current?.images) return []
  // 有些上游记录共用地址，不让重复项成为一张可翻阅的照片。
  const sources = new Set<string>()
  for (const image of current.images) {
    const source = availableSource(image, current.unavailable)
    if (source) sources.add(source)
  }
  // 目录封面仅用于没有可用站点照片的情况。
  if (sources.size) return [...sources]
  const cover = availableSource(current.item.image, current.unavailable)
  return cover ? [cover] : []
})
const src = computed(() => gallery.value[index.value])

// 首尾相连，只有两张图时也能用任意方向切换。
function moveImage(step: number) {
  const count = gallery.value.length
  if (count > 1) index.value = (index.value + count + step) % count
}

function rejectImage(event: Event) {
  const image = event.currentTarget as HTMLImageElement
  const current = description.value
  const source = src.value
  if (!dialog.value?.open || !current || !source || image !== photo.value) return
  // 翻图与重新打开都会换节点；同时核对尚未完成渲染的来源及会话。
  if (image.dataset.session !== String(current.session) || image.getAttribute('src') !== source) return
  // 如果失败的照片没有替代来源，跟进后继照片；末张失败时回到新的末张。
  current.unavailable.add(source)
  index.value = Math.min(index.value, Math.max(0, gallery.value.length - 1))
}

function descriptionText(markup: string) {
  // template 内容属于惰性文档；不把上游节点挂进页面，也不触发其中的资源请求。
  const template = document.createElement('template')
  template.innerHTML = markup
  const parts: string[] = []
  function collect(parent: Node) {
    for (const child of parent.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) parts.push(child.nodeValue ?? '')
      if (child.nodeType !== Node.ELEMENT_NODE) continue
      const tag = (child as Element).localName
      // 资源标签里的后备文字不是作者正文，不随普通文本遍历。
      if (/^(?:script|style|template|noscript|iframe|object|embed|img|picture|audio|video|svg|canvas)$/.test(tag)) continue
      if (tag === 'br') {
        parts.push('\n')
        continue
      }
      const paragraph = /^(?:p|div|h[1-6]|blockquote|section|article|pre|hr|figure|ul|ol|table)$/.test(tag)
      if (paragraph) parts.push('\n\n')
      if (tag === 'li') parts.push('\n• ')
      collect(child)
      if (paragraph) parts.push('\n\n')
      if (tag === 'li' || tag === 'tr') parts.push('\n')
      if (tag === 'td' || tag === 'th') parts.push(' ')
    }
  }
  collect(template.content)
  // shortcut: 只处理 Nexus 常用 BBCode，发现上游使用新标记时再扩充。
  return parts.join('')
    .replace(/\[(img|video|youtube|vimeo|media|embed|audio|soundcloud)(?:=[^\]\r\n]*)?\][\s\S]*?\[\/\1\]/gi, '')
    .replace(/\[\/?(?:img|video|youtube|vimeo|media|embed|audio|soundcloud)(?:=[^\]\r\n]*)?\]/gi, '')
    .replace(/\[\/?(?:list|quote|line|hr|br)(?:=[^\]\r\n]*)?\]/gi, '\n')
    .replace(/\s*\[\*\]/g, '\n• ')
    .replace(/\[\/?(?:b|i|u|s|strike|sub|sup|font|size|color|highlight|align|center|left|right|justify|url|email|spoiler|code|heading|h[1-6])(?:=[^\]\r\n]*)?\]/gi, '')
    .replace(/[^\S\n]*\n[^\S\n]*/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()
}

async function show(game: string, provider: RemoteModProvider, item: RemoteModItem) {
  // 公共介绍不要求安装任务或 Nexus 密钥，与附件流程保持独立。
  const modal = dialog.value
  const bridge = window.ssmt4Desktop?.remoteMods
  if (!modal || !bridge) return
  const request = { session: ++session, item, provider, unavailable: reactive(new Set<string>()) }
  index.value = 0
  description.value = request
  // 先渲染标题与关闭按钮，再让原生对话框移动焦点并朗读名称。
  await nextTick()
  if (description.value !== request) return
  if (!modal.open) modal.showModal()
  try {
    const reply = await bridge.description(game, provider, item.id)
    // 同时检验请求和原生开关状态：Esc 已关闭时，close 事件可能尚未派发。
    if (description.value !== request || !modal.open) return
    if ('error' in reply) throw reply
    description.value = { ...request, text: descriptionText(reply.description), images: reply.images }
  } catch (cause) {
    if (description.value !== request || !modal.open) return
    // 正文读取失败仍可看目录封面、打开原站；只向当前会话报告诊断。
    description.value = { ...request, images: [], failed: true }
    const notice = t('mods.remote.descriptionFailed')
    showNotification('error', item.name, handledFailure('migoto_read', cause, { gameId: game, notice }))
  }
}

function closed() {
  // 原生 close 事件可能晚于同一对话框重新打开，不清除新会话。
  if (!dialog.value?.open) description.value = undefined
}

// 目录切换和组件卸载主动结束会话，不依赖浏览器稍后派发的 close。
function close() {
  description.value = undefined
  if (dialog.value?.open) dialog.value.close()
}

onBeforeUnmount(close)
defineExpose({ show, close })
</script>

<template>
  <dialog
    :id="`${id}-description`" ref="dialog" class="modal remote-description"
    :aria-labelledby="`${id}-description-title`" @close="closed"
  >
    <div v-if="description" class="modal-box">
      <header class="remote-description__header">
        <div class="remote-description__heading">
          <h3 :id="`${id}-description-title`" :title="description.item.name">{{ description.item.name }}</h3>
          <div class="remote-description__meta">
            <span v-if="description.item.author" :title="description.item.author">
              {{ t('mods.remote.descriptionAuthor', { author: description.item.author }) }}
            </span>
            <span v-if="description.item.category" class="badge badge-sm badge-ghost" :title="description.item.category">
              {{ description.item.category }}
            </span>
            <span class="remote-description__provider">{{ t(`mods.remote.sources.${description.provider}`) }}</span>
          </div>
        </div>
        <!-- 由原生表单处理键盘提交，Esc 也走同一清理逻辑。 -->
        <form method="dialog">
          <button class="btn btn-ghost btn-square btn-sm remote-description__close"
            :aria-label="t('game.common.close')" :title="t('game.common.close')" autofocus>
            <AppIcon name="close" />
          </button>
        </form>
      </header>
      <!-- 以会话重建中段，不沿用上一个条目的滚动位置或图片节点。
           中段可聚焦，纯文字或单图也支持键盘滚动。 -->
      <div :key="description.session" class="remote-description__scroll" role="region"
        :aria-label="t('mods.remote.descriptionContent')" tabindex="0">
        <!-- 只挂载当前来源，不用隐藏节点预载其它照片。 -->
        <figure v-if="src" class="remote-description__gallery">
          <img :key="src" ref="photo" :data-session="description.session"
            :alt="t('mods.remote.descriptionImage', { name: description.item.name })"
            referrerpolicy="no-referrer" decoding="async" :src="src" @error="rejectImage" />
          <figcaption v-if="gallery.length > 1" class="remote-description__navigation">
            <button type="button" class="btn btn-ghost btn-square btn-sm remote-description__previous"
              :aria-label="t('mods.remote.descriptionPrevious')" @click="moveImage(-1)">
              <AppIcon name="chevron" />
            </button>
            <span role="status">{{ t('mods.remote.descriptionPosition', { current: index + 1, count: gallery.length }) }}</span>
            <button type="button" class="btn btn-ghost btn-square btn-sm remote-description__next"
              :aria-label="t('mods.remote.descriptionNext')" @click="moveImage(1)">
              <AppIcon name="chevron" />
            </button>
          </figcaption>
        </figure>
        <div class="remote-description__body" aria-live="polite">
          <p v-if="description.failed">{{ t('mods.remote.descriptionFailed') }}</p>
          <p v-else-if="description.text === undefined">
            <span class="loading loading-spinner loading-xs" aria-hidden="true"></span>
            {{ t('mods.remote.descriptionLoading') }}
          </p>
          <p v-else>{{ description.text || t('mods.remote.descriptionEmpty') }}</p>
        </div>
      </div>
      <!-- 原站入口不放在滚动容器中，也不依赖正文加载结果。 -->
      <footer class="remote-description__footer">
        <!-- 普通点击与中键都交给工作区统一处理，保留系统浏览器路由与诊断。 -->
        <a :href="description.item.url" target="_blank" rel="noopener noreferrer" class="btn btn-sm"
          @click="emit('openSite', $event, description.item.url, description.item.name)"
          @auxclick.middle="emit('openSite', $event, description.item.url, description.item.name)">
          <AppIcon name="external" />{{ t('mods.remote.descriptionWebsite') }}
        </a>
      </footer>
    </div>
  </dialog>
</template>

<style scoped>
.modal-box {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
  width: min(38rem, calc(100% - 2rem));
  max-width: none;
  /* 大窗口最多使用八成高度，小窗口仍保留上下各 24 像素。 */
  max-height: min(80dvh, calc(100dvh - 48px));
  padding: clamp(0.625rem, 3vw, 1.25rem);
  /* 外框不滚动，短正文保持自然高度；中段独立缩小，页眉与原站入口始终可见。 */
  overflow: clip;
  overflow-wrap: anywhere;
  background: var(--appearance-card);
  color: var(--text);
}

/* 长标题不占用关闭按钮的空间，第二列始终贴近右上。 */
.remote-description__header {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: start;
  gap: 0.5rem;
  flex: none;
}

/* 标题可折行，超长名称仍保留给辅助技术与原生提示。 */
.remote-description__heading h3 {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  overflow: hidden;
  margin: 0 0 0.25rem;
  font-size: 1.0625rem;
  font-weight: 650;
}

.remote-description__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 0.625rem;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

/* 元数据标签可以换行，单个过长标签在所属行内截断。 */
.remote-description__meta > span {
  display: block;
  max-inline-size: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 不让图片或长正文的最小尺寸撑开外框；滚动到边缘也不传给背景。 */
.remote-description__scroll {
  min-block-size: 0;
  overflow: auto;
  overscroll-behavior: contain;
}

.remote-description__gallery {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  justify-items: center;
  gap: 0.375rem;
  margin: 0 0 0.75rem;
}

.remote-description__gallery img {
  display: block;
  max-inline-size: 100%;
  /* 保留图像比例，同时为文字与翻图按钮留出视口空间。 */
  max-block-size: min(19rem, 40dvh);
  object-fit: contain;
  border-radius: var(--radius-field);
}

.remote-description__navigation {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 0.375rem;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

/* 复用现有向下箭头，不另外维护左右两个图标。 */
.remote-description__previous svg { rotate: 90deg; }
.remote-description__next svg { rotate: -90deg; }

/* 解析后的段落换行作为文本保留，不需要渲染外站标记。 */
.remote-description__body p {
  margin: 0;
  white-space: pre-wrap;
  line-height: 1.55;
}

.remote-description__footer {
  display: flex;
  justify-content: flex-end;
  flex: none;
}

/* 极窄窗口下让译文换行，而不是把原站按钮挤出可见范围。 */
.remote-description__footer a {
  max-inline-size: 100%;
  white-space: normal;
}

.remote-description button svg,
.remote-description__footer svg {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

/* 短窗口优先留出可滚动正文的位置，缩短外框上下留白。 */
@media (max-height: 420px) {
  .modal-box { gap: 0.5rem; padding-block: 0.625rem; }
  .remote-description__heading h3 { -webkit-line-clamp: 1; }
}
</style>
