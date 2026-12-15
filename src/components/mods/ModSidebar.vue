<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import type { GameModSummary } from '@/features/mods/model'
import type { ModManagerLink } from '@/features/mods/managers'

const props = defineProps<{
  games: GameModSummary[]
  gameId: string
  manager: ModManagerLink
  modsDirectory: string
}>()
const emit = defineEmits<{ selectGame: [id: string] }>()
const t = useUiText()
const search = useTemplateRef<HTMLInputElement>('search')
const searching = ref(false)
const query = ref('')
// 自定义名称不会取代原名。搜索时两个名称都可命中同一个游戏。
const visibleGames = computed(() => {
  const term = query.value.trim().toLowerCase()
  return props.games.filter(entry => [entry.displayName, entry.game.name].some(name => name.toLowerCase().includes(term)))
})

async function toggleSearch() {
  searching.value = !searching.value
  query.value = ''
  await nextTick()
  search.value?.focus()
}
</script>

<template>
  <aside class="mods__sidebar" :aria-label="t('mods.workspace.games')">
    <header>
      <input v-if="searching" ref="search" v-model="query" type="search" :aria-label="t('mods.workspace.search')"
        :placeholder="t('mods.workspace.search')" @keydown.esc="toggleSearch" />
      <strong v-else>{{ t('mods.workspace.games') }}</strong>
      <button type="button" :aria-expanded="searching" :aria-label="t('mods.workspace.search')"
        :title="t('mods.workspace.search')" :disabled="!games.length" @click="toggleSearch">
        <AppIcon :name="searching ? 'close' : 'search'" />
      </button>
    </header>
    <nav class="game-picker" :aria-label="t('mods.overview.currentGame')">
      <button v-for="entry in visibleGames" :key="entry.game.id" type="button" :value="entry.game.id"
        :aria-current="entry.game.id === gameId ? 'true' : undefined" :title="entry.displayName" :aria-label="entry.displayName"
        @click="emit('selectGame', entry.game.id)">
        <GameIcon :game="entry.game" class="game-icon" />
        <span>
          <strong>{{ entry.displayName }}</strong>
          <small v-if="entry.displayName !== entry.game.name">{{ entry.game.name }}</small>
        </span>
      </button>
      <p v-if="!visibleGames.length" role="status">{{ t('mods.overview.noGames') }}</p>
    </nav>
    <div class="sidebar-context">
      <NuxtLink :to="{ name: 'downloads' }" :title="t('mods.workspace.queue')" :aria-label="t('mods.workspace.queue')">
        <AppIcon name="download" /><span>{{ t('mods.workspace.queue') }}</span>
      </NuxtLink>
      <NuxtLink class="sidebar-shortcut" :to="{ name: 'settings', query: { section: manager.id, game: gameId || undefined } }"
        :title="t(manager.label)" :aria-label="t(manager.label)">
        <AppIcon name="settings" /><span>{{ t(manager.label) }}</span>
      </NuxtLink>
      <code v-if="modsDirectory" class="sidebar-path" dir="ltr" :title="modsDirectory">{{ modsDirectory }}</code>
    </div>
  </aside>
</template>

<style scoped>
/* 游戏长列表独立滚动，固定的两个入口始终可达。 */
.mods__sidebar {
  display: flex;
  flex-direction: column;
  gap: .65rem;
  padding: 1.15rem .875rem;
  border-inline-end: 1px solid var(--surface-border);
  background: var(--sidebar);
  color: var(--muted);
  min-inline-size: 0;
  min-block-size: 0;
}
header, button, a { display: flex; align-items: center; gap: .75rem; }
header { justify-content: space-between; padding-inline-start: .75rem; font-size: .79rem; }
header button { padding: .5rem; }
input { width: 100%; min-width: 0; border: none; background: transparent; color: var(--text); }
button, a { border: 0; border-radius: .65rem; color: inherit; background: transparent; text-align: start; text-decoration: none; cursor: pointer; }
button:hover, a:hover { background: var(--hover); }
header svg, a svg { width: 1.125rem; flex: none; }
.game-picker { flex: 1; overflow: auto; scrollbar-width: thin; }
.game-picker button { position: relative; width: 100%; padding: .75rem; color: var(--text); margin-bottom: .35rem; }
.game-picker button[aria-current] { background: var(--selected); color: var(--focus); }
.game-picker button[aria-current]::before {
  position: absolute;
  content: "";
  inset-inline-start: 0;
  height: 45%;
  width: 3px;
  border-radius: 2px;
  background: currentColor;
}
.game-icon { flex: none; width: 2.375rem; height: 2.375rem; border-radius: .55rem; object-fit: cover; }
span { min-width: 0; }
strong, small, .sidebar-path { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.game-picker strong, a, p { font-size: .875rem; }
small, .sidebar-path { font-size: .73rem; margin-top: .15rem; color: var(--muted); }
a { padding: .65rem .75rem; }
.sidebar-path { border-top: 1px solid var(--surface-border); padding: 1rem .4rem 0; margin-top: .75rem; direction: rtl; }

/* 窄窗口沿用同一组可聚焦按钮，名称由 aria-label 提供。 */
@media (max-width: 65rem) {
  .mods__sidebar { padding: .75rem .45rem; }
  header:not(:has(input)), .sidebar-path, span:not(.game-icon), p { display: none; }
  header:has(input) { padding: 0; justify-content: center; }
  header input { display: none; }
  .game-picker button, a { justify-content: center; padding: .55rem; }
}
@media (max-width: 42rem) {
  .mods__sidebar, .game-picker, .sidebar-context { display: flex; flex-direction: row; }
  .mods__sidebar { padding: .2rem .5rem; border-bottom: 1px solid var(--surface-border); }
  .game-picker button { width: auto; margin: 0; }
  .game-icon { width: 1.9rem; height: 1.9rem; }
}
</style>
