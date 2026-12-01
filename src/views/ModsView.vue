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
  games,
  pinned,
  busy,
  migotoSnapshot,
  gameEntries,
  selectedGameId,
  selectedEntry,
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

function switchSection(section: ModSection) {
  const query = { ...route.query }
  if (section === 'local') delete query.tab
  else query.tab = section
  void router.replace({ name: 'mods', query })
}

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
      :local-mod-total="currentLocalMods.length"
      :global-enabled="Boolean(migotoSnapshot?.enabled)"
      :selected-entry="selectedEntry"
      :mods-directory="modsDirectory"
      @select-section="switchSection"
    />

    <section class="mods__content" :aria-label="t(`mods.nav.${activeSection}`)">
      <div class="mods-form">
        <ModOverviewCard
          :available="available"
          :busy="busy"
          :games="gameEntries"
          :selected-game-id="selectedGameId"
          :selected-entry="selectedEntry"
          :migoto-snapshot="migotoSnapshot"
          :total-games-count="totalGamesCount"
          :pinned-count="pinned.length"
          :migoto-enabled-games-count="migotoEnabledGamesCount"
          :supported-importers-count="supportedImportersCount"
          :loaded-mods-count="loadedModsCount"
          :disabled-mods-count="disabledModsCount"
          @select-game="handleSelectGame"
          @refresh="refreshAll"
        />

        <LocalModsPanel
          v-if="activeSection === 'local'"
          :available="available"
          :selected-entry="selectedEntry"
          :mods="currentLocalMods"
          :mods-directory="modsDirectory"
          :disabled-mods-directory="disabledModsDirectory"
          :shader-fixes-directory="shaderFixesDirectory"
          :preferences="modPreferences"
          :busy="localModBusy"
          @change="changeLocalMods"
          @refresh="refreshLocalMods()"
          @open-folder="openModFolder"
        />
        <RemoteModsPanel
          v-else-if="activeSection === 'remote'"
          :has-remote-bridge="hasRemoteBridge"
          :remote-loading="remoteLoading"
          :action-busy="remoteActionBusy"
          :catalog="remoteCatalog"
          :sites="remoteSites"
          :provider="remoteProvider"
          :details="remoteDetails"
          :selected-entry="selectedEntry"
          :mods-directory="disabledModsDirectory"
          @refresh="refreshRemoteMods"
          @download="downloadRemoteMod"
          @inspect="inspectRemoteMod"
          @nexus-token="updateNexusToken"
          @close-details="closeRemoteDetails"
        />
        <ModSettingsPanel
          v-else
          :available="available"
          :selected-entry="selectedEntry"
          :install-status="installStatus"
          :install-reading="installReading"
          :global-enabled="Boolean(migotoSnapshot?.enabled)"
          :mods-directory="modsDirectory"
          :shader-fixes-directory="shaderFixesDirectory"
          :preferences="modPreferences"
          :toggling-game-migoto="togglingGameMigoto"
          @toggle-game-migoto="toggleSelectedGameMigoto"
          @update-preferences="updateModPreferences"
          @reset-preferences="resetModPreferences"
        />
      </div>
    </section>
  </div>
</template>

<style scoped>
/* 沿用设置页的双栏分栏与表面/边框/强调色令牌，保持全站菜单与表单观感一致。 */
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
  grid-template-columns: clamp(11.5rem, 21vw, 16rem) minmax(0, 1fr);
  block-size: calc(100dvh - var(--titlebar-height) - 2px);
  min-inline-size: 0;
}

.mods__content {
  padding: 0.5rem clamp(0.5rem, 0.9vw, 1rem);
  overflow: auto;
  scrollbar-width: thin;
}

.mods-form {
  container-type: inline-size;
  display: flex;
  flex-direction: column;
  gap: clamp(0.875rem, 1.5vw, 1.375rem);
  min-block-size: 100%;
  padding: clamp(0.875rem, 2vw, 1.75rem);
  border: 1px solid light-dark(#dfe2e8, #25272b);
  border-radius: 0.875rem;
  background: light-dark(#f6f7f9, #14171a);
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

@media (max-width: 36rem) {
  .mods-page {
    grid-template-columns: 8.5rem minmax(0, 1fr);
  }
}
</style>
