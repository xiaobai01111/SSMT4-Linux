<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import { gameCoverSources } from '@/features/games/info'
import type { MigotoMode } from '@/features/games/launch'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import type { GameModSummary } from '@/features/mods/model'

const props = defineProps<{
  available: boolean
  busy: boolean
  games: GameModSummary[]
  selectedGameId: string
  selectedEntry?: GameModSummary
  migotoMode?: MigotoMode
  migotoSnapshot?: MigotoSnapshot
  totalGamesCount: number
  pinnedCount: number
  migotoEnabledGamesCount: number
  supportedImportersCount: number
  loadedModsCount?: number
  disabledModsCount?: number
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
// 三项状态按「全局 → 当前游戏 → 资源部署」的启用链排列，任一环缺失都会阻止 Mod 加载。
const deploymentReady = computed(() => {
  const importer = props.selectedEntry?.importer
  const mode = props.migotoMode ?? 'dx11'
  return mode === 'dx11' ? Boolean(importer?.deployment) : importer?.dx12Deployments?.includes(mode)
})
const gameToggleStatus = computed(() => {
  if (!props.selectedEntry) return 'mods.sidebar.noGame'
  if (!props.selectedEntry.importer) return 'mods.sidebar.noImporter'
  return props.selectedEntry.migotoEnabled ? 'mods.sidebar.gameEnabled' : 'mods.sidebar.gameDisabled'
})
</script>

<template>
  <section class="overview-card" :aria-labelledby="`${id}-heading`">
    <img v-if="cover" :key="cover" class="overview-cover" :src="cover" alt="" draggable="false" @error="fallbackCover" />

    <div class="overview-header">
      <div class="overview-identity">
        <div v-if="selectedEntry" class="overview-game-avatar">
          <GameIcon :game="selectedEntry.game" class="overview-game-avatar__img" />
        </div>
        <div v-else class="overview-game-avatar overview-game-avatar--fallback" aria-hidden="true">
          <AppIcon name="box" />
        </div>

        <div class="overview-heading">
          <h2 :id="`${id}-heading`" class="overview-title">{{ t('mods.eyebrow') }}</h2>
          <div class="overview-status">
            <span v-if="migotoSnapshot" class="badge badge-xs" :class="globalEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t(globalEnabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}
            </span>
            <span class="badge badge-xs" :class="selectedEntry?.migotoEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t('mods.sidebar.gameStatus') }} · {{ t(gameToggleStatus) }}
            </span>
            <span v-if="selectedEntry?.importer" class="badge badge-xs" :class="deploymentReady ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t('mods.sidebar.deployment') }} · {{ t(deploymentReady ? 'mods.sidebar.deployed' : 'mods.sidebar.notDeployed') }}
            </span>
            <span v-if="importerBadge" class="badge badge-xs badge-soft badge-info">{{ importerBadge }}</span>
            <span v-if="taskBadge" class="badge badge-xs badge-ghost technical">#{{ taskBadge }}</span>
          </div>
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

    <dl class="overview-stats" role="region" :aria-label="t('mods.overview.metrics')">
      <div class="stat-cell" data-tone="loaded">
        <dt>{{ t('mods.overview.loadedMods') }}</dt>
        <dd class="stat-value stat-value--info tabular-nums">{{ loadedModsCount ?? t('migoto.check.status.unknown') }}</dd>
      </div>
      <div class="stat-cell" data-tone="disabled">
        <dt>{{ t('mods.overview.disabledMods') }}</dt>
        <dd class="stat-value stat-value--muted tabular-nums">{{ disabledModsCount ?? t('migoto.check.status.unknown') }}</dd>
      </div>
      <div class="stat-cell" data-tone="migoto">
        <dt>{{ t('mods.overview.migotoEnabledGames') }}</dt>
        <dd class="stat-value tabular-nums" :class="{ 'stat-value--success': globalEnabled }">{{ migotoEnabledGamesCount }}</dd>
        <p class="stat-desc">{{ t('mods.overview.migotoEnabledDesc', { importers: supportedImportersCount }) }}</p>
      </div>
      <div class="stat-cell" data-tone="total">
        <dt>{{ t('mods.overview.totalGames') }}</dt>
        <dd class="stat-value tabular-nums">{{ totalGamesCount }}</dd>
        <p class="stat-desc">{{ t('mods.overview.totalGamesDesc', { pinned: pinnedCount }) }}</p>
      </div>
    </dl>
  </section>
</template>

<style scoped>
/* 工作区头把「选游戏、看状态、刷新」收在一条里：左侧身份与启用链状态，右侧操作。
   统计压成一行指标，不再用四张大数字卡片占据列表上方的空间。 */
.overview-card {
  position: relative;
  isolation: isolate;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

/* 封面只作为右侧氛围底图，压低透明度并向左侧渐隐，文字始终落在纯色区域。 */
.overview-cover {
  position: absolute;
  inset: 0 0 0 auto;
  z-index: -1;
  width: 42%;
  height: 100%;
  object-fit: cover;
  object-position: center 22%;
  opacity: 0.14;
  mask-image: linear-gradient(to right, transparent, black 70%);
  pointer-events: none;
}

.overview-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1.25rem;
  padding: 0.875rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

.overview-identity {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  min-inline-size: 0;
}

.overview-game-avatar {
  flex: none;
  inline-size: 2.5rem;
  block-size: 2.5rem;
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

.overview-heading {
  display: grid;
  gap: 0.3125rem;
  min-inline-size: 0;
}

.overview-title {
  margin: 0;
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  font-weight: 650;
  line-height: 1.3;
}

.overview-status {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem;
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

/* 指标条：每格为「标签 + 数字」，说明文字只挂在需要解释口径的两格上。 */
.overview-stats {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 1px;
  margin: 0;
  background: var(--appearance-border);
}

.stat-cell {
  display: grid;
  align-content: start;
  gap: 0.125rem;
  min-inline-size: 0;
  padding: 0.625rem var(--group-inset);
  background: var(--appearance-card);
}

.stat-cell dt {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 500;
}

.stat-value {
  margin: 0;
  font-size: 1.25rem;
  font-weight: 700;
  line-height: 1.3;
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
  margin: 0;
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
