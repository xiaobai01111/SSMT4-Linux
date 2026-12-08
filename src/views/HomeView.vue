<script setup lang="ts">
import 'daisyui/components/button.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import ContentBackdrop from '@/components/layout/ContentBackdrop.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import { gameBackground } from '@/features/games/info'

const GameSettingsDialog = defineAsyncComponent(() => import('@/components/games/profile/GameSettingsDialog.vue'))
const settingsSection = ref<'info' | 'install' | null>(null)
const menu = useTemplateRef<HTMLElement>('menu')
const pins = useTemplateRef<HTMLElement>('pins')
const scrollEdges = reactive({ left: false, right: false })
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const { loaded, games, pinned, current, busy, change } = useHomeGames()
useInitialPageLoad(() => !loaded.value)
const background = useGameArtwork(() => current.value, 'background')
const saved = useSavedGameInfo(games)
const customBackground = computed(() => gameBackground(saved.infoFor(current.value)))

const t = useUiText()
const { status, reading, readError, refresh: loadStatus } = useGameInstallStatus(() => current.value?.id)
const installed = computed(() => status.value?.installed), imported = computed(() => status.value?.imported)
const label = computed(() => imported.value ? `game.import.${imported.value.state}`
  : installed.value ? 'game.home.manageInstall' : 'game.settings.installTab')
const { available, publisherAvailable, configured, phase, start, startPublisher, stop } = useGameStart(
  () => current.value, () => settingsSection.value !== null,
)
const launchable = computed(() => {
  // 未读到宿主登记时，不能用配置的自定义路径推断没有外部绑定。
  if (desktop?.downloads && !status.value) return false
  // 正文离线不影响独立的 C: 启动器；普通外部绑定必须通过宿主的根目录和入口检查。
  if (installed.value?.entryInPrefix) return installed.value.online
  if (imported.value) return !imported.value.associated && imported.value.state === 'ready'
  return configured.value || installed.value?.online
})
const showGameAction = computed(() => available && current.value && (phase.value !== 'idle' || launchable.value))
const launchLocked = computed(() => reading.value || status.value?.maintenance?.phase === 'running' ||
  [status.value?.externalUpdate?.phase, status.value?.repair?.phase].some(phase => phase === 'checking' || phase === 'applying'))
const gameActionEnabled = computed(() => !busy.value && (phase.value === 'running' || (phase.value === 'idle' && !launchLocked.value)))
const gameActionLabels: Record<typeof phase.value, string> = {
  checking: 'game.launch.checking',
  unavailable: 'game.launch.statusUnavailable',
  idle: 'game.launch.start',
  starting: 'game.launch.starting',
  running: 'game.launch.stop',
  stopping: 'game.launch.stopping',
  finishing: 'game.launch.finishing',
}

function closeSettings() {
  settingsSection.value = null
  if (!reading.value) void loadStatus()
}

function removeCurrent() {
  menu.value?.hidePopover()
  if (current.value) void change('remove', current.value.id)
}

function updateScrollEdges() {
  const el = pins.value
  if (!el) {
    scrollEdges.left = false
    scrollEdges.right = false
    return
  }
  scrollEdges.left = el.scrollLeft > 2
  scrollEdges.right = el.scrollLeft + el.clientWidth < el.scrollWidth - 2
}

// 仅在 Dock 列表内部滚动，避免 scrollIntoView 带动外层视图产生意外位移。
function ensureCurrentVisible(behavior: ScrollBehavior = 'smooth') {
  const container = pins.value
  const item = container?.querySelector<HTMLElement>('[aria-pressed="true"]')
  if (!container || !item) return
  const pad = 16
  const cRect = container.getBoundingClientRect()
  const iRect = item.getBoundingClientRect()
  const resolved = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ? 'auto' : behavior
  if (iRect.left < cRect.left + pad) {
    container.scrollTo({ left: container.scrollLeft + (iRect.left - cRect.left) - pad, behavior: resolved })
  } else if (iRect.right > cRect.right - pad) {
    container.scrollTo({ left: container.scrollLeft + (iRect.right - cRect.right) + pad, behavior: resolved })
  }
}

function onPinsWheel(event: WheelEvent) {
  const container = pins.value
  if (!container || container.scrollWidth <= container.clientWidth) return
  // 鼠标垂直滚轮转为横向滚动，触控板已有横向位移时保留原方向。
  const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY
  if (!delta) return
  event.preventDefault()
  container.scrollLeft += delta
}

watch(pins, (el, _, onCleanup) => {
  if (!el) {
    updateScrollEdges()
    return
  }
  ensureCurrentVisible('auto')
  updateScrollEdges()
  if (typeof ResizeObserver === 'undefined') return
  const observer = new ResizeObserver(() => updateScrollEdges())
  observer.observe(el)
  onCleanup(() => observer.disconnect())
}, { flush: 'post' })

watch(() => [pinned.value.length, current.value?.id] as const, async () => {
  await nextTick()
  ensureCurrentVisible('smooth')
  updateScrollEdges()
})

useHead(() => ({ title: t('game.home.title') }))
</script>

<template>
  <section class="home" :aria-label="t('game.home.title')">
    <ContentBackdrop class="home__backdrop" :source="loaded ? background : null"
      :custom="customBackground" :video-paused="settingsSection !== null" />

    <div class="launch-bar" role="group" :aria-label="t('game.home.launchBar')">
      <div class="launch-bar__games">
        <div
          v-if="pinned.length"
          ref="pins"
          class="launch-bar__pins"
          :class="{ 'launch-bar__pins--fade-left': scrollEdges.left, 'launch-bar__pins--fade-right': scrollEdges.right }"
          @scroll="updateScrollEdges"
          @wheel="onPinsWheel"
        >
          <button v-for="game in pinned" :key="game.id" class="launch-bar__game" type="button"
            :aria-label="saved.name(game)" :title="saved.name(game)" :aria-pressed="game.id === current?.id"
            :disabled="busy" @click="change('select', game.id)">
            <GameIcon :game="game" />
          </button>
        </div>
        <NuxtLink :to="{ name: 'library' }" class="launch-bar__add"
          :aria-label="t('game.home.addGame')" :title="t('game.home.addGame')">
          <AppIcon name="plus" />
        </NuxtLink>
      </div>

      <div class="launch-bar__actions">
        <button v-if="showGameAction" class="launch-bar__download" type="button" aria-live="polite"
          :disabled="!gameActionEnabled" @click="phase === 'running' ? stop() : launchable && start()">
          {{ t(gameActionLabels[phase]) }}
        </button>
        <button
          type="button"
          class="launch-bar__download"
          :class="{ 'launch-bar__download--secondary': showGameAction }"
          aria-haspopup="dialog"
          aria-live="polite"
          :disabled="!loaded || busy || !current"
          @click="settingsSection = 'install'"
        >
          <AppIcon :name="imported ? 'folder' : 'download'" />
          {{ t(label) }}
        </button>
        <span class="launch-bar__divider" aria-hidden="true"></span>
        <button type="button" class="launch-bar__icon" aria-haspopup="dialog" :disabled="!loaded || busy"
          :aria-label="t('game.settings.title')" :title="t('game.settings.title')" @click="settingsSection = 'info'">
          <AppIcon name="settings" />
        </button>
        <button type="button" class="launch-bar__icon" popovertarget="game-menu" :aria-label="t('game.home.more')" :title="t('game.home.more')">
          <AppIcon name="more" />
        </button>
      </div>
    </div>

    <GameSettingsDialog v-if="settingsSection" :key="current?.id" :initial-section="settingsSection" :game="current"
      :status="status" :read-error="readError" :reading="reading" :refresh="loadStatus"
      :start-launcher="publisherAvailable ? startPublisher : undefined" :launcher-busy="phase !== 'idle'" @closed="closeSettings" />
    <div id="game-menu" ref="menu" class="app-popover app-popover--menu home__popover--menu" popover="auto">
      <button v-if="current" type="button" :disabled="busy" @click="removeCurrent">{{ t('game.home.remove') }}</button>
      <NuxtLink :to="{ name: 'about' }">{{ t('game.home.about') }}</NuxtLink>
      <button v-if="desktop" type="button" @click="menu?.hidePopover(); desktop.quit()">{{ t('game.home.quit') }}</button>
    </div>
  </section>
</template>

<style scoped>
.home {
  position: relative;
  isolation: isolate;
  --dock-width: clamp(36rem, 47vw, 58rem);
  --dock-height: clamp(4rem, 4.35vw, 5.375rem);
  --dock-gutter: clamp(0.625rem, 1.5vw, 1.5rem);
  --dock-bottom: clamp(1rem, 4.5dvh, 3rem);
  display: flex;
  flex: 1;
  flex-direction: column;
  align-items: center;
  justify-content: flex-end;
  min-inline-size: 0;
  padding: 1rem var(--dock-gutter) var(--dock-bottom);
}

.home__backdrop {
  --wallpaper-position: 82% center;
  z-index: -2;
}

.home::before {
  position: absolute;
  z-index: -1;
  inset: 0;
  pointer-events: none;
  background:
    linear-gradient(180deg, #0b0d1226, #0b0d120d 50%, #0c0f151c 63%, color-mix(in srgb, var(--canvas) 72%, transparent) 86%, var(--canvas)),
    radial-gradient(ellipse at 55% 36%, #0c0f142e 12%, #0d0f136b 58%, #0c0e12b3);
  content: '';
}

.launch-bar {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 1px auto;
  column-gap: var(--dock-gutter);
  align-items: center;
  inline-size: var(--dock-width);
  max-inline-size: 100%;
  block-size: var(--dock-height);
  padding-inline: clamp(0.5rem, 0.72vw, 0.875rem);
  border: 1px solid var(--surface-border);
  border-radius: 1.125rem;
  background: var(--surface);
  box-shadow: 0 0.75rem 2rem #0004;
}

.launch-bar::before {
  grid-area: 1 / 2;
  block-size: 56%;
  background: var(--surface-border);
  content: '';
}

.home__game-name { inline-size: var(--dock-width); max-inline-size: 100%; }
.home__game-name {
  margin: 0 0 0.75rem;
  font-size: clamp(1.5rem, 2.5vw, 2.5rem);
  line-height: 1.18;
  color: white;
  text-shadow: 0 1px 6px #000, 0 2px 18px #000b;
  overflow-wrap: anywhere;
}
.home__popover--menu button { border: 0; background: transparent; color: inherit; }
.home__popover--menu button { width: 100%; padding: 0.375rem 0.75rem; border-radius: 0.5rem; text-align: start; }
.home__popover--menu button:hover { background: var(--hover); }
.launch-bar__games, .launch-bar__pins { display: flex; align-items: center; gap: 0.45rem; min-width: 0; }
.launch-bar__games { grid-area: 1 / 1; }
.launch-bar__pins {
  --pin-fade-left: black;
  --pin-fade-right: black;
  overflow-x: auto;
  scrollbar-width: none;
  padding-inline: 0.125rem;
  scroll-padding-inline: 1rem;
  mask-image: linear-gradient(to right, var(--pin-fade-left), black 1rem, black calc(100% - 1rem), var(--pin-fade-right));
}
.launch-bar__pins--fade-left { --pin-fade-left: transparent; }
.launch-bar__pins--fade-right { --pin-fade-right: transparent; }
.launch-bar__game {
  flex: none; width: calc(var(--dock-height) - 1.25rem); aspect-ratio: 1; padding: 2px;
  border: 2px solid transparent; border-radius: 0.85rem; background: transparent;
}
.launch-bar__game .game-icon { width: 100%; height: 100%; border-radius: 0.55rem; }
.launch-bar__game[aria-pressed="true"] { border-color: var(--focus); }
.launch-bar__game:hover { background: var(--hover); }

.launch-bar__add,
.launch-bar__icon {
  display: grid;
  place-items: center;
  padding: 0;
  background: transparent;
  color: var(--muted);
}

.launch-bar__add:hover,
.launch-bar__icon:hover {
  background: var(--hover);
  color: var(--text);
}

.launch-bar__add {
  flex: none;
  text-decoration: none;
  block-size: calc(var(--dock-height) - 1.25rem);
  aspect-ratio: 1;
  border: 1px dashed var(--muted);
  border-radius: 0.9375rem;
}

.launch-bar__add svg {
  inline-size: clamp(1.25rem, 1.35vw, 1.5rem);
}

.launch-bar__actions {
  grid-area: 1 / -2;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: clamp(0.25rem, 0.57vw, 0.75rem);
}

.launch-bar__download {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  min-block-size: clamp(2.375rem, 2.15vw, 2.625rem);
  padding-inline: clamp(0.75rem, 1.38vw, 1.75rem);
  border: 1px solid var(--text);
  border-radius: 0.75rem;
  background: var(--text);
  color: var(--canvas);
  font-size: clamp(0.8125rem, 0.78vw, 0.9375rem);
  font-weight: 550;
  white-space: nowrap;
}

.launch-bar__download:hover {
  background: light-dark(#393d4c, #fff);
}

.launch-bar__download:active {
  background: light-dark(#343040, #dce0e9);
}

.launch-bar__download--secondary {
  border-color: var(--surface-border);
  background: transparent;
  color: var(--text);
}

.launch-bar__download--secondary:hover { background: var(--hover); }

.launch-bar__download svg {
  inline-size: 1.0625rem;
}

.launch-bar__divider {
  inline-size: 1px;
  block-size: 1.5rem;
  background: var(--surface-border);
}

.launch-bar__icon {
  inline-size: 2.25rem;
  block-size: 2.25rem;
  border: 0;
  border-radius: 0.625rem;
}

.launch-bar__icon svg {
  inline-size: 1.25rem;
}

.home__popover--menu {
  inset-block: auto calc(var(--dock-bottom) + var(--dock-height) + 0.625rem);
  inset-inline: auto max(var(--dock-gutter), calc((100vw - var(--dock-width)) / 2));
}

@media (max-width: 35rem) {
  .launch-bar {
    grid-template-columns: minmax(0, 1fr) auto;
    column-gap: 0.625rem;
  }

  .launch-bar::before {
    display: none;
  }
}
</style>
