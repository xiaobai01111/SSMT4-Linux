<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { deploymentStatus } from '@/features/mods/libraryModes'
import { gameCoverSources } from '@/features/games/info'
import type { ModManagerLink } from '@/features/mods/managers'
import { migotoImporterLabel, loaderVersion } from '@/features/games/migoto'
import type { MigotoMode } from '@/features/games/launch'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import type { GameModSummary } from '@/features/mods/model'

const props = defineProps<{
  available: boolean
  busy: boolean
  manager: ModManagerLink
  issue?: string
  mode?: MigotoMode
  selectedEntry?: GameModSummary
  // 原生库尚未读完也要显示原生工作区，避免短暂借用普通目录的统计。
  overtone?: { total?: number, presets?: number }
  migotoSnapshot?: MigotoSnapshot
  totalGamesCount: number
  pinnedCount: number
  migotoEnabledGamesCount: number
  supportedImportersCount: number
  loadedModsCount?: number
  disabledModsCount?: number
}>()

const emit = defineEmits<{
  refresh: []
}>()

const t = useUiText()
const id = useId()
const artwork = useSavedGameInfo()
const { source: cover, fallback: fallbackCover } = useGameImage(
  () => props.selectedEntry?.game,
  'background',
  () => gameCoverSources(artwork.infoFor(props.selectedEntry?.game)),
)

const importer = computed(() => props.selectedEntry?.importer)
const game = computed(() => props.selectedEntry?.game)
const saved = computed(() => props.mode ? migotoImporterLabel(props.mode, importer.value) : t(props.issue ?? 'migoto.check.status.unknown'))
const version = computed(() => props.mode && loaderVersion(props.mode, importer.value))
const enabled = computed(() => props.mode && props.selectedEntry?.migotoEnabled && props.migotoSnapshot?.enabled)
const settings = computed(() => ({ name: 'settings', query: { section: props.manager.id, game: game.value?.id } }))
</script>

<template>
  <section class="overview-card" :aria-labelledby="`${id}-heading`">
    <img v-if="cover" :key="cover" class="overview-cover" :src="cover" alt="" draggable="false" @error="fallbackCover" />
    <div class="game-heading">
      <h1 :id="`${id}-heading`" class="overview-title">{{ selectedEntry?.displayName ?? t('mods.sidebar.noGame') }}</h1>
      <span v-if="game && game.name !== selectedEntry?.displayName">{{ game.name }}</span>
    </div>
    <div class="overview-controls">
      <span v-if="selectedEntry" class="assigned-loader"><AppIcon name="box" />{{ saved }}</span>
      <NuxtLink v-if="game" class="launch-link" :class="{ active: enabled }" :to="settings">
        {{ mode ? t(enabled ? 'mods.workspace.active' : 'mods.workspace.inactive') : t('mods.settings.openMigotoManager') }}
        <AppIcon name="chevron" />
      </NuxtLink>
      <button v-if="available" type="button" class="btn btn-ghost btn-square btn-sm refresh" :title="t('mods.actions.refresh')"
        :aria-label="t('mods.actions.refresh')" :disabled="busy" @click="emit('refresh')">
        <span v-if="busy" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <AppIcon v-else name="refresh" />
      </button>
      <button type="button" class="btn btn-ghost btn-square btn-sm" :popovertarget="id + '-stats'"
        :title="t('mods.overview.metrics')" :aria-label="t('mods.overview.metrics')"><AppIcon name="more" /></button>
    </div>

    <div :id="id + '-stats'" class="overview-status" popover>
      <strong>{{ t(overtone ? 'mods.overtone.workspace' : 'mods.overview.metrics') }}</strong>
      <span v-if="importer?.taskId">{{ importer.name }} · #{{ importer.taskId }}</span>
      <span v-if="migotoSnapshot">{{ t(migotoSnapshot.enabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}</span>
      <span v-if="importer && mode">{{ t(overtone ? 'mods.overtone.deployment' : 'mods.sidebar.deployment') }} · {{ t(deploymentStatus(mode, importer)) }}</span>
      <span v-if="overtone && version">{{ t('mods.overtone.version', { version }) }}</span>
      <span v-if="mode">{{ t('migoto.mode.savedMode', { mode: saved }) }}</span>
      <dl class="overview-stats" role="region" :aria-label="t('mods.overview.metrics')">
        <div v-if="overtone" class="stat-cell" data-tone="library">
          <dt>{{ t('mods.overtone.total') }}</dt>
          <dd class="stat-value tabular-nums">{{ overtone.total ?? t('migoto.check.status.unknown') }}</dd>
        </div>
        <div class="stat-cell" data-tone="loaded">
          <dt>{{ t(overtone ? 'mods.overtone.loaded' : 'mods.overview.loadedMods') }}</dt>
          <dd class="stat-value stat-value--info tabular-nums">{{ loadedModsCount ?? t('migoto.check.status.unknown') }}</dd>
        </div>
        <div class="stat-cell" data-tone="disabled">
          <dt>{{ t(overtone ? 'mods.overtone.disabled' : 'mods.overview.disabledMods') }}</dt>
          <dd class="stat-value stat-value--muted tabular-nums">{{ disabledModsCount ?? t('migoto.check.status.unknown') }}</dd>
        </div>
        <div v-if="overtone" class="stat-cell" data-tone="presets">
          <dt>{{ t('mods.overtone.presets') }}</dt>
          <dd class="stat-value stat-value--info tabular-nums">{{ overtone.presets ?? t('migoto.check.status.unknown') }}</dd>
        </div>
        <div v-else class="stat-cell" data-tone="migoto">
          <dt>{{ t('mods.overview.migotoEnabledGames') }}</dt>
          <dd class="stat-value tabular-nums" :class="{ 'stat-value--success': migotoSnapshot?.enabled }">{{ migotoEnabledGamesCount }}</dd>
          <p class="stat-desc">{{ t('mods.overview.migotoEnabledDesc', { importers: supportedImportersCount }) }}</p>
        </div>
        <div v-if="!overtone" class="stat-cell" data-tone="total">
          <dt>{{ t('mods.overview.totalGames') }}</dt>
          <dd class="stat-value tabular-nums">{{ totalGamesCount }}</dd>
          <p class="stat-desc">{{ t('mods.overview.totalGamesDesc', { pinned: pinnedCount }) }}</p>
        </div>
      </dl>
    </div>
  </section>
</template>

<style scoped>
/* 只在左侧标题和底部导航后铺设同色遮罩，横幅来自用户封面或游戏资源。 */
.overview-card {
  position: relative;
  isolation: isolate;
  padding: clamp(1.25rem, 3vw, 2.4rem) 0 1.8rem;
  flex: none;
}
.overview-cover, .overview-card::before {
  position: absolute;
  inset: 0 calc(-1 * var(--page-inset)) auto;
  width: calc(100% + 2 * var(--page-inset));
  height: calc(100% + 3.75rem);
  object-fit: cover;
  object-position: 55% 14%;
  pointer-events: none;
  z-index: -2;
}
.overview-card::before {
  content: "";
  z-index: -1;
  background: linear-gradient(to right, var(--canvas), color-mix(in srgb, var(--canvas) 89%, transparent) 22%, transparent 76%),
    linear-gradient(to top, var(--canvas), color-mix(in srgb, var(--canvas) 95%, transparent) 16%, color-mix(in srgb, var(--canvas) 32%, transparent) 86%);
}
.game-heading, .overview-controls, .launch-link { display: flex; flex-wrap: wrap; align-items: center; gap: .8rem; }
.game-heading { align-items: baseline; color: var(--muted); margin-bottom: 1.1rem; overflow-wrap: anywhere; }
h1 { font-size: clamp(1.55rem, 2.3vw, 2.25rem); color: var(--text); line-height: 1.3; margin: 0; }
.overview-controls { gap: .5rem; font-size: .84rem; }
svg { width: 1rem; height: 1rem; flex: none; }
.assigned-loader { display: inline-flex; align-items: center; gap: .5rem; font-weight: 600; overflow-wrap: anywhere; }
.assigned-loader svg { color: var(--appearance-accent); }
.launch-link { text-decoration: none; font-size: .8125rem; color: var(--muted); gap: .3rem; padding: .35rem; }
.launch-link.active { color: var(--color-success); }
.launch-link::before { content: ""; width: .45rem; height: .45rem; border-radius: 50%; background: currentColor; margin-right: .25rem; }
.launch-link svg { transform: rotate(-90deg); width: .8rem; }
.launch-link:hover { text-decoration: underline; }
.refresh { margin-inline-start: auto; }
.overview-controls .btn-ghost { color: var(--muted); background-color: color-mix(in srgb, var(--canvas) 60%, transparent); }
[popover] {
  inset: auto;
  position-area: bottom span-right;
  position-try-fallbacks: flip-inline, flip-block;
  margin: .45rem 0;
  max-width: calc(100vw - 1.5rem);
  width: 21.5rem;
  max-height: min(66dvh, 32rem);
  overflow: auto;
  padding: .5rem;
  border: 1px solid var(--surface-border);
  border-radius: var(--radius-box);
  background: var(--surface);
  color: var(--text);
  font-size: .85rem;
  box-shadow: 0 1rem 2rem #0003;
}
[popover] strong, .overview-status span { display: block; padding: .45rem .65rem; }
.overview-status { position-area: bottom span-left; }
p, .overview-status span, dt { color: var(--muted); font-size: .78rem; overflow-wrap: anywhere; }
.overview-stats { display: grid; grid-template-columns: 1fr 1fr; gap: .65rem; padding: .65rem; margin: 0; }
dd { margin: 0; font-size: 1.25rem; }
.stat-desc { margin: 0; }
@container (max-width: 38rem) {
  .overview-card { padding-block: 1rem; }
  .overview-cover { opacity: .45; }
  .overview-controls { gap: .35rem; }
  .game-heading { font-size: .85rem; }
}
</style>
