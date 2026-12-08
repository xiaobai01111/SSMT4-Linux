<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameLibraryCard from '@/components/games/GameLibraryCard.vue'
import { gameCoverSources } from '@/features/games/info'

const { available, loaded, games, pinned, current, busy, failure, refresh, change } = useHomeGames()
useInitialPageLoad(() => !loaded.value)
const saved = useSavedGameInfo(games)
// 封面只读取当前工作区，Dock 为空时取列表首款游戏。
const featured = computed(() => current.value ?? games.value[0])
const { source: cover, fallback: fallbackCover } = useGameImage(
  () => featured.value, 'background', () => gameCoverSources(saved.infoFor(featured.value)),
)
const pinnedIds = computed(() => new Set(pinned.value.map(game => game.id)))
const t = useUiText()
useHead(() => ({ title: t('game.library.title') }))
useFeedbackNotice(() => available ? undefined : {
  type: 'info', title: t('game.library.title'), text: t('game.library.desktopOnly'),
})

// 直接把游戏设为当前工作区并留在游戏库；未在 Dock 的游戏由原生层在选择时一并登记。
function select(id: string) {
  return change('select', id)
}
</script>

<template>
  <section class="game-library" aria-labelledby="library-title">
    <header class="library-header">
      <img v-if="cover" :key="cover" class="library-cover" :src="cover" alt="" @error="fallbackCover" />
      <div class="library-intro">
        <span class="eyebrow"><AppIcon name="layers" />{{ t('game.library.workspaceManager') }}</span>
        <h1 id="library-title">{{ t('game.library.title') }}</h1>
        <p>{{ t('game.library.intro') }}</p>
      </div>
    </header>

    <div class="library-toolbar">
      <h2>{{ t('game.library.allGames') }}
        <span v-if="available && loaded && (games.length || !failure)" class="badge badge-sm">{{ games.length }}</span>
        <span v-if="pinned.length" class="badge badge-sm badge-dock">{{ t('game.library.dockCount', { n: pinned.length }) }}</span>
      </h2>
      <button v-if="available" type="button" class="btn btn-sm" :disabled="busy" @click="refresh">
        <AppIcon name="refresh" />{{ t('game.library.refresh') }}
      </button>
    </div>

    <div v-if="available && !games.length && (busy || !failure)" class="library-notice" role="status">
      <AppIcon :name="busy || !loaded ? 'refresh' : 'folder'" />
      <p v-if="busy || !loaded">{{ t('game.common.loading') }}</p>
      <template v-else>
        <p>{{ t('game.library.empty') }}</p>
        <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'resource-check' } }">{{ t('game.library.checkResources') }}</NuxtLink>
      </template>
    </div>

    <ul v-if="games.length" class="library-grid" :aria-busy="busy">
      <GameLibraryCard v-for="game in games" :key="game.id" :game="game" :current="game.id === current?.id"
        :pinned="pinnedIds.has(game.id)" :busy="busy" @select="select(game.id)" @remove="change('remove', game.id)" />
    </ul>
  </section>
</template>

<style scoped>
.game-library {
  --color-base-100: var(--surface);
  --color-base-200: var(--sidebar);
  --color-base-300: var(--surface-border);
  --color-base-content: var(--text);
  --size-field: 0.25rem;
  --radius-field: 0.5rem;
  --radius-box: 0.875rem;
  --border: 1px;
  --depth: 0;
  inline-size: min(100%, 120rem);
  margin-inline: auto;
  padding: clamp(1rem, 2.5vw, 2.5rem);
}
.library-header {
  position: relative;
  isolation: isolate;
  display: flex;
  align-items: flex-end;
  min-block-size: clamp(11rem, 17vw, 16rem);
  overflow: hidden;
  border: 1px solid var(--surface-border);
  border-radius: var(--radius-box);
  background: repeating-linear-gradient(125deg, transparent 0 1.5rem, var(--selected) 1.5rem calc(1.5rem + 1px)),
    linear-gradient(100deg, var(--surface) 35%, color-mix(in srgb, var(--focus) 18%, var(--surface)));
}
/* 图片独立于标题层，在右侧渐显；解码失败时保留主题底纹。 */
.library-cover {
  position: absolute;
  z-index: -1;
  inset: 0 0 0 auto;
  width: 66%;
  height: 100%;
  object-fit: cover;
  object-position: center 16%;
  mask-image: linear-gradient(to right, transparent, black 70%);
}
.library-intro {
  width: fit-content;
  max-width: 62%;
  padding: clamp(1.25rem, 2.5vw, 2.25rem);
  background: linear-gradient(to right, var(--surface) 75%, transparent);
}
.eyebrow, .library-toolbar, .library-toolbar h2 { display: flex; align-items: center; }
.eyebrow { gap: 0.5rem; white-space: nowrap; color: var(--focus); font-size: 0.8125rem; font-weight: 650; }
h1 { margin: 0.4rem 0; font-size: clamp(1.875rem, 4vw, 3rem); line-height: 1.18; }
p { margin: 0; color: var(--muted); }
.library-toolbar { justify-content: space-between; gap: 1rem; margin: 2rem 0 1rem; flex-wrap: wrap; }
.library-toolbar h2 { margin: 0; gap: 0.625rem; font-size: 1.125rem; }
.badge {
  --radius-selector: 1rem;
  color: var(--muted);
  background: var(--sidebar);
  border-color: var(--surface-border);
  font-variant-numeric: tabular-nums;
}
.badge-dock { color: var(--focus); background: var(--selected); }
.library-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 18rem), 1fr));
  gap: 1rem;
  margin: 0;
  padding: 0;
  list-style: none;
}
.btn { border: 1px solid var(--surface-border); color: var(--text); text-decoration: none; }
.btn:enabled:hover, a.btn:hover { border-color: var(--focus); }
.btn:disabled { color: var(--muted); }
.btn svg, .eyebrow svg { width: 1rem; height: 1rem; flex: none; }
.library-notice {
  display: grid;
  justify-items: center;
  gap: 0.875rem;
  padding: 2.5rem 1rem;
  text-align: center;
  border: 1px dashed var(--surface-border);
  border-radius: var(--radius-box);
  background: var(--surface);
}
.library-notice > svg { box-sizing: content-box; width: 1.5rem; height: 1.5rem; padding: 0.75rem; border-radius: 50%; color: var(--focus); background: var(--selected); }
@media (max-width: 36rem) {
  .library-intro { max-width: 85%; }
  .library-toolbar { margin-block-start: 1.5rem; }
}
</style>
