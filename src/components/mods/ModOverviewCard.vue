<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import { gameCoverSources } from '@/features/games/info'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import type { GameModSummary } from '@/features/mods/model'

const props = defineProps<{
  available: boolean
  busy: boolean
  games: GameModSummary[]
  selectedGameId: string
  selectedEntry?: GameModSummary
  migotoSnapshot?: MigotoSnapshot
  totalGamesCount: number
  pinnedCount: number
  migotoEnabledGamesCount: number
  supportedImportersCount: number
  loadedModsCount: number
  disabledModsCount: number
}>()

const emit = defineEmits<{
  selectGame: [gameId: string]
  refresh: []
}>()

const t = useUiText()
const id = useId()
const saved = useSavedGameInfo()
const { source: cover, fallback: fallbackCover } = useGameImage(
  () => props.selectedEntry?.game,
  'background',
  () => gameCoverSources(saved.infoFor(props.selectedEntry?.game)),
)

const globalEnabled = computed(() => Boolean(props.migotoSnapshot?.enabled))
const importerBadge = computed(() => props.selectedEntry?.importer?.name)
const taskBadge = computed(() => props.selectedEntry?.importer?.taskId)
</script>

<template>
  <section class="overview-card" :aria-labelledby="`${id}-heading`">
    <div class="overview-top">
      <img v-if="cover" :key="cover" class="overview-cover" :src="cover" alt="" draggable="false" @error="fallbackCover" />
      <div class="overview-header">
        <div class="overview-identity">
          <div v-if="selectedEntry" class="overview-game-avatar">
            <GameIcon :game="selectedEntry.game" class="overview-game-avatar__img" />
          </div>
          <div v-else class="overview-game-avatar overview-game-avatar--fallback" aria-hidden="true">
            <AppIcon name="box" />
          </div>

          <div class="overview-heading-row">
            <h2 :id="`${id}-heading`" class="overview-title">{{ t('mods.eyebrow') }}</h2>
            <span v-if="migotoSnapshot" class="badge badge-xs" :class="globalEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t(globalEnabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}
            </span>
            <span v-if="importerBadge" class="badge badge-xs badge-soft badge-info">{{ importerBadge }}</span>
            <span v-if="taskBadge" class="badge badge-xs badge-ghost technical">#{{ taskBadge }}</span>
          </div>
        </div>

        <div class="overview-controls">
          <div class="game-picker">
            <label :for="`${id}-game`" class="game-picker__label">{{ t('mods.overview.currentGame') }}</label>
            <select
              :id="`${id}-game`"
              :value="selectedGameId"
              class="select select-sm game-picker__select"
              :disabled="!games.length"
              @change="emit('selectGame', ($event.currentTarget as HTMLSelectElement).value)"
            >
              <option v-if="!games.length" value="" disabled>{{ t('mods.overview.noGames') }}</option>
              <option v-for="entry in games" :key="entry.game.id" :value="entry.game.id">
                {{ entry.displayName }}{{ entry.importer ? ` · ${entry.importer.name}` : '' }}
              </option>
            </select>
          </div>

          <button v-if="available" type="button" class="btn btn-sm" :disabled="busy" @click="emit('refresh')">
            <span v-if="busy" class="loading loading-spinner loading-xs" aria-hidden="true" />
            <AppIcon v-else name="refresh" />
            {{ t('mods.actions.refresh') }}
          </button>
        </div>
      </div>
    </div>

    <div class="overview-stats" role="region" :aria-label="t('mods.overview.metrics')">
      <article class="stat-cell" data-tone="total">
        <div class="stat-title">{{ t('mods.overview.totalGames') }}</div>
        <div class="stat-value tabular-nums">{{ totalGamesCount }}</div>
        <div class="stat-desc">{{ t('mods.overview.totalGamesDesc', { pinned: pinnedCount }) }}</div>
      </article>

      <article class="stat-cell" data-tone="migoto">
        <div class="stat-title">{{ t('mods.overview.migotoEnabledGames') }}</div>
        <div class="stat-value tabular-nums" :class="{ 'stat-value--success': globalEnabled }">{{ migotoEnabledGamesCount }}</div>
        <div class="stat-desc">{{ t('mods.overview.migotoEnabledDesc', { importers: supportedImportersCount }) }}</div>
      </article>

      <article class="stat-cell" data-tone="loaded">
        <div class="stat-title">{{ t('mods.overview.loadedMods') }}</div>
        <div class="stat-value stat-value--info tabular-nums">{{ loadedModsCount }}</div>
      </article>

      <article class="stat-cell" data-tone="disabled">
        <div class="stat-title">{{ t('mods.overview.disabledMods') }}</div>
        <div class="stat-value stat-value--muted tabular-nums">{{ disabledModsCount }}</div>
      </article>
    </div>
  </section>
</template>

<style scoped>
/* 参考设置维护面板的扁平分组容器与四格统计单元格，去掉浮动动画与斜纹渐变背景。 */
.overview-card {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

.overview-top {
  position: relative;
  isolation: isolate;
  overflow: hidden;
  border-block-end: 1px solid var(--appearance-border);
}

/* 保留可选封面底图但压低透明度，保证文字与设置页面一样清晰可读。 */
.overview-cover {
  position: absolute;
  inset: 0 0 0 auto;
  z-index: -1;
  width: 48%;
  height: 100%;
  object-fit: cover;
  object-position: center 22%;
  opacity: 0.16;
  mask-image: linear-gradient(to right, transparent, black 70%);
  pointer-events: none;
}

.overview-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1.25rem;
  padding: 1rem var(--group-inset);
  background: linear-gradient(90deg, var(--appearance-card) 42%, transparent);
}

.overview-identity {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  min-inline-size: 0;
}

.overview-game-avatar {
  flex: none;
  inline-size: 2.75rem;
  block-size: 2.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.5rem;
  background: var(--color-base-200);
  overflow: hidden;
}

.overview-game-avatar__img {
  inline-size: 100%;
  block-size: 100%;
  border-radius: 0;
  font-size: 1.125rem;
}

.overview-game-avatar--fallback {
  display: grid;
  place-items: center;
  color: var(--appearance-accent);
}

.overview-game-avatar--fallback svg {
  inline-size: 1.25rem;
  block-size: 1.25rem;
}

.overview-heading-row {
  display: flex;
  min-inline-size: 0;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4375rem;
}

.overview-title {
  margin: 0;
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  font-weight: 650;
  line-height: 1.35;
}

.overview-controls,
.game-picker {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.overview-controls svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.game-picker__label {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 600;
  white-space: nowrap;
}

.game-picker__select {
  min-inline-size: 11rem;
  max-inline-size: 17rem;
  background: var(--color-base-200);
}

.overview-stats {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  background: var(--appearance-border);
  gap: 1px;
}

.stat-cell {
  display: grid;
  align-content: start;
  gap: 0.1875rem;
  min-inline-size: 0;
  padding: 0.8125rem var(--group-inset);
  background: var(--appearance-card);
}

.stat-title {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 500;
}

.stat-value {
  font-size: clamp(1.375rem, 2.2cqi, 1.75rem);
  font-weight: 700;
  line-height: 1.25;
}

.stat-value--success {
  color: var(--color-success);
}

.stat-value--info {
  color: var(--color-info);
}

.stat-value--muted {
  color: var(--appearance-muted);
}

.stat-desc {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  overflow-wrap: anywhere;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.technical {
  font-family: ui-monospace, monospace;
}

@container (max-width: 56rem) {
  .overview-stats {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@container (max-width: 28rem) {
  .overview-stats {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
