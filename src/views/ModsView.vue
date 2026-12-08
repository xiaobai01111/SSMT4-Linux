<script setup lang="ts">
import LocalModsPanel from '@/components/mods/LocalModsPanel.vue'
import ModOverviewCard from '@/components/mods/ModOverviewCard.vue'
import ModSettingsPanel from '@/components/mods/ModSettingsPanel.vue'
import ModSidebar from '@/components/mods/ModSidebar.vue'
import RemoteModsPanel from '@/components/mods/RemoteModsPanel.vue'
import { resolveModSection, type ModSection } from '@/features/mods/model'

const route = useRoute()
const router = useRouter()
const t = useUiText()

const requestedGameId = computed(() => typeof route.query.game === 'string' ? route.query.game : '')
const activeSection = computed<ModSection>(() => resolveModSection(route.query.tab))

const {
  available,
  pinned,
  busy,
  migotoSnapshot,
  gameEntries,
  selectedGameId,
  selectedEntry,
  selectedProfile,
  installStatus,
  installReading,
  totalGamesCount,
  migotoEnabledGamesCount,
  supportedImportersCount,
  currentLocalMods,
  loadedModsCount,
  disabledModsCount,
  modsDirectory,
  disabledModsDirectory,
  shaderFixesDirectory,
  modPreferences,
  togglingGameMigoto,
  localModBusy,
  localModBlocked,
  hasRemoteBridge,
  remoteCatalog,
  remoteSites,
  remoteProvider,
  remoteDetails,
  remoteLoading,
  remoteActionBusy,
  refreshLocalMods,
  changeLocalMods,
  openModFolder,
  refreshRemoteMods,
  downloadRemoteMod,
  inspectRemoteMod,
  updateNexusToken,
  closeRemoteDetails,
  selectGame,
  refreshAll,
  updateModPreferences,
  resetModPreferences,
  toggleSelectedGameMigoto,
} = useModWorkspace(() => requestedGameId.value)
useInitialPageLoad(() => busy.value)

function workspacePath(path: string) {
  return localModBlocked.value ? '' : path
}

// 分区只写 tab 参数，其余查询参数原样保留，深链接来源不会因切换而丢失。
function switchSection(section: ModSection) {
  const query = { ...route.query }
  if (section === 'local') delete query.tab
  else query.tab = section
  void router.replace({ name: 'mods', query })
}

// 下拉选中的游戏同步回地址栏，刷新页面后仍回到同一工作区。
function handleSelectGame(gameId: string) {
  selectGame(gameId)
  if (!route.query.game) return
  const query = { ...route.query, game: gameId }
  void router.replace({ name: 'mods', query })
}

useHead(() => ({ title: t('mods.pageTitle', { section: t(`mods.nav.${activeSection.value}`) }) }))
</script>

<template>
  <div class="mods-page">
    <ModSidebar
      :active-section="activeSection"
      :local-mod-total="localModBlocked ? undefined : currentLocalMods.length"
      :mods-directory="workspacePath(modsDirectory)"
      @select-section="switchSection"
    />

    <section class="mods__content" :aria-label="t(`mods.nav.${activeSection}`)">
      <ModOverviewCard
        :available="available"
        :busy="busy"
        :games="gameEntries"
        :selected-game-id="selectedGameId"
        :selected-entry="selectedEntry"
        :migoto-mode="selectedProfile?.launch.migotoMode"
        :migoto-snapshot="migotoSnapshot"
        :total-games-count="totalGamesCount"
        :pinned-count="pinned.length"
        :migoto-enabled-games-count="migotoEnabledGamesCount"
        :supported-importers-count="supportedImportersCount"
        :loaded-mods-count="localModBlocked ? undefined : loadedModsCount"
        :disabled-mods-count="localModBlocked ? undefined : disabledModsCount"
        @select-game="handleSelectGame"
        @refresh="refreshAll"
      />

      <LocalModsPanel
        v-if="activeSection === 'local'"
        class="mods__panel"
        :available="available"
        :selected-entry="selectedEntry"
        :mods="currentLocalMods"
        :mods-directory="workspacePath(modsDirectory)"
        :disabled-mods-directory="workspacePath(disabledModsDirectory)"
        :shader-fixes-directory="workspacePath(shaderFixesDirectory)"
        :preferences="modPreferences"
        :busy="localModBusy"
        :blocked="localModBlocked"
        @change="changeLocalMods"
        @refresh="refreshLocalMods()"
        @open-folder="openModFolder"
      />
      <RemoteModsPanel
        v-else-if="activeSection === 'remote'"
        class="mods__panel"
        :has-remote-bridge="hasRemoteBridge"
        :remote-loading="remoteLoading"
        :action-busy="remoteActionBusy"
        :catalog="remoteCatalog"
        :sites="remoteSites"
        :provider="remoteProvider"
        :details="remoteDetails"
        :selected-entry="selectedEntry"
        :mods-directory="workspacePath(disabledModsDirectory)"
        :update-nexus-token="updateNexusToken"
        @refresh="refreshRemoteMods"
        @download="downloadRemoteMod"
        @inspect="inspectRemoteMod"
        @close-details="closeRemoteDetails"
      />
      <ModSettingsPanel
        v-else
        class="mods__panel"
        :available="available"
        :selected-entry="selectedEntry"
        :profile="selectedProfile"
        :install-status="installStatus"
        :install-reading="installReading"
        :global-enabled="Boolean(migotoSnapshot?.enabled)"
        :mods-directory="workspacePath(modsDirectory)"
        :shader-fixes-directory="workspacePath(shaderFixesDirectory)"
        :preferences="modPreferences"
        :toggling-game-migoto="togglingGameMigoto"
        @toggle-game-migoto="toggleSelectedGameMigoto"
        @update-preferences="updateModPreferences"
        @reset-preferences="resetModPreferences"
      />
    </section>
  </div>
</template>

<style scoped>
/* 页面只有两层：左侧导航与右侧内容。内容区不再套边框容器，
   各个面板自带表面与分隔，避免出现框套框的多余层次。 */
.mods-page {
  --appearance-card: light-dark(#fff, #1a1c1e);
  --appearance-border: light-dark(#d6d9de, #303235);
  --appearance-muted: light-dark(#575d67, #aaadb4);
  --appearance-accent: light-dark(#0864ac, #459fff);
  --group-inset: clamp(0.75rem, 1.5vw, 1.375rem);
  --color-base-100: var(--appearance-card);
  --color-base-200: light-dark(#eef0f3, #202327);
  --color-base-300: var(--appearance-border);
  --color-base-content: var(--text);
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
  --color-primary: light-dark(#0864ac, #256ca9);
  --color-primary-content: #fff;
  --color-info: light-dark(#0864ac, #6cb4ff);
  --color-info-content: light-dark(#fff, #06213a);
  --color-success: light-dark(#1d6b3a, #7fd69c);
  --color-success-content: light-dark(#fff, #0b2615);
  --color-warning: light-dark(#8a4a06, #ffb766);
  --color-warning-content: light-dark(#fff, #2e1702);
  --color-error: light-dark(#942e23, #ffb1a7);
  --color-error-content: light-dark(#fff, #301310);
  --border: 1px;
  --radius-box: 0.75rem;
  --radius-field: 0.5rem;
  --radius-selector: 0.25rem;
  --size-field: 0.25rem;
  --size-selector: 0.25rem;
  --depth: 0;
  --noise: 0;
  display: grid;
  flex: 1;
  grid-template-columns: clamp(11.5rem, 19vw, 14.5rem) minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr);
  block-size: 100%;
  min-inline-size: 0;
  min-block-size: 0;
}

/* 面板之间只靠间距分组；容器查询以内容区宽度为基准，各面板据此切换列数。 */
.mods__content {
  container-type: inline-size;
  display: flex;
  flex-direction: column;
  gap: clamp(0.75rem, 1.2vw, 1.125rem);
  min-inline-size: 0;
  padding: clamp(0.75rem, 1.4vw, 1.25rem);
  overflow: auto;
  scrollbar-gutter: stable;
  scrollbar-width: thin;
}

.mods-page :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.mods-page :deep(:disabled) {
  color: var(--appearance-muted);
  cursor: default;
}

.mods-page :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.mods__panel {
  animation: content-reveal 180ms var(--ease-enter) backwards;
}

@media (prefers-reduced-motion: reduce) {
  .mods__panel {
    animation: none;
  }
}

@media (max-width: 36rem) {
  .mods-page {
    grid-template-columns: 8.5rem minmax(0, 1fr);
  }
}
</style>
