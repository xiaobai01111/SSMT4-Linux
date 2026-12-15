<script setup lang="ts">
import OvertonePanel from '@/components/mods/OvertonePanel.vue'
import { useOvertoneLibrary } from '@/composables/mods/useOvertoneLibrary'
import LocalModsPanel from '@/components/mods/LocalModsPanel.vue'
import ModOverviewCard from '@/components/mods/ModOverviewCard.vue'
import ModSettingsPanel from '@/components/mods/ModSettingsPanel.vue'
import ModSidebar from '@/components/mods/ModSidebar.vue'
import RemoteModsPanel from '@/components/mods/RemoteModsPanel.vue'
import { formatGameDataSubdir, resolveModSection } from '@/features/mods/model'
import { managerForMode, modManagement } from '@/features/mods/managers'

const route = useRoute()
const router = useRouter()
const t = useUiText()

const requestedGameId = computed(() => typeof route.query.game === 'string' ? route.query.game : '')

const {
  available,
  pinned,
  busy,
  migotoSnapshot,
  gameEntries,
  selectedGameId,
  selectedEntry,
  selectedImporter,
  assignment,
  assignmentIssue,
  native,
  workspace,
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
  preferencesReadOnly,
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
  updateCredential,
  closeRemoteDetails,
  selectGame,
  refreshAll,
  updateModPreferences,
  resetModPreferences,
  verifyTarget,
  loadWorkspaceDetails,
} = useModWorkspace(() => requestedGameId.value)
useInitialPageLoad(() => busy.value)

const layout = ref<'grid' | 'list'>('grid')
const activeSection = computed(() => resolveModSection(route.query.tab))
// 切换分区时展示当前游戏和正在管理的方案。调整同一页的偏好时保留滚动位置。
const content = useTemplateRef<HTMLElement>('content')
watch(activeSection, () => {
  if (content.value) content.value.scrollTop = 0
}, { flush: 'post' })
const mode = computed(() => assignment.value?.mode)
const manager = computed(() => mode.value ? managerForMode(mode.value) : modManagement)
const target = computed(() => {
  const importer = selectedImporter.value
  if (!native.value || busy.value || !mode.value || !importer) return
  return { gameId: importer.gameId, taskId: importer.taskId, mode: mode.value }
})
const library = useOvertoneLibrary(target, { verifyTarget, refreshOnFocus: false })
const nativePath = computed(() => formatGameDataSubdir(
  migotoSnapshot.value?.dataDir ?? '', target.value?.taskId, assignment.value?.nativeFolder ?? '',
))
const activeCount = computed(() => library.view.value?.entries.filter(item => item.enabled).length)
const inactiveCount = computed(() => library.view.value?.entries.filter(item => !item.enabled).length)

// 只重置界面偏好，不隐式启用全局开关，也不改变任何游戏的分配。
async function restoreDefaults() {
  if (modPreferences.value.canEdit && await resetModPreferences()) layout.value = 'grid'
}

function workspacePath(path: string) {
  return localModBlocked.value ? '' : path
}

const switching = computed(() => busy.value || localModBusy.value || remoteActionBusy.value || library.busy.value)

// 从独立设置窗口返回时重新读取分配。系统文件选择器返回时，等待导入完成再刷新。
let pendingFocus = false
function onFocus() {
  pendingFocus = switching.value
  if (!pendingFocus) void loadWorkspaceDetails()
}
// 同一次读写中发生多次切回窗口，只排队一次，避免丢掉其他窗口里的改派。
watch(switching, active => {
  if (!active && pendingFocus) onFocus()
})
onMounted(() => window.addEventListener('focus', onFocus))
onScopeDispose(() => window.removeEventListener('focus', onFocus))

function handleSelectGame(gameId: string) {
  if (gameId === selectedGameId.value) return
  selectGame(gameId)
  const query = { ...route.query }
  delete query.workspace
  delete query.mode
  if (query.tab && resolveModSection(query.tab) === 'local') delete query.tab
  query.game = gameId
  void router.replace({ name: 'mods', query })
}

useHead(() => ({ title: t('mods.pageTitle', { section: t(`mods.nav.${activeSection.value}`) }) }))
</script>

<template>
  <div class="mods-page">
    <ModSidebar
      :games="gameEntries"
      :game-id="selectedGameId"
      @select-game="handleSelectGame"
      :manager="manager"
      :mods-directory="native ? nativePath : workspacePath(modsDirectory)"
    />

    <section ref="content" class="mods__content" :aria-label="t(`mods.nav.${activeSection}`)">
      <ModOverviewCard
        :available="available"
        :busy="switching"
        :manager="manager"
        :mode="mode"
        :issue="assignmentIssue"
        :overtone="native ? { total: library.view.value?.entries.length, presets: library.view.value?.presets.length } : undefined"
        :selected-entry="selectedEntry"
        :migoto-snapshot="migotoSnapshot"
        :total-games-count="totalGamesCount"
        :pinned-count="pinned.length"
        :migoto-enabled-games-count="migotoEnabledGamesCount"
        :supported-importers-count="supportedImportersCount"
        :loaded-mods-count="native ? activeCount : localModBlocked ? undefined : loadedModsCount"
        :disabled-mods-count="native ? inactiveCount : localModBlocked ? undefined : disabledModsCount"
        @refresh="refreshAll"
      />

      <OvertonePanel
        v-model:layout="layout"
        v-if="native && activeSection === 'local'"
        :key="`${selectedGameId}:${selectedImporter?.taskId}:${mode}`"
        class="mods__panel"
        :library="library"
        :manager="manager.id"
        :default-filter="modPreferences.defaultFilter"
        :game-id="selectedGameId"
        :installed="Boolean(target?.taskId)"
      />
      <LocalModsPanel
        v-model:layout="layout"
        v-else-if="activeSection === 'local'"
        class="mods__panel"
        :available="available"
        :selected-entry="selectedEntry"
        :workspace="workspace"
        :issue="assignmentIssue"
        :mods="currentLocalMods"
        :mods-directory="workspacePath(modsDirectory)"
        :disabled-mods-directory="workspacePath(disabledModsDirectory)"
        :shader-fixes-directory="workspacePath(shaderFixesDirectory)"
        :preferences="modPreferences"
        :busy="localModBusy || busy"
        :blocked="localModBlocked"
        @change="changeLocalMods"
        @refresh="refreshLocalMods()"
        @open-folder="openModFolder"
      />
      <RemoteModsPanel
        v-model:layout="layout"
        v-else-if="activeSection === 'remote'"
        class="mods__panel"
        :native-library="native"
        :issue="assignmentIssue"
        :has-remote-bridge="hasRemoteBridge"
        :remote-loading="remoteLoading"
        :action-busy="remoteActionBusy || busy"
        :catalog="remoteCatalog"
        :sites="remoteSites"
        :provider="remoteProvider"
        :details="remoteDetails"
        :selected-entry="selectedEntry"
        :mods-directory="workspacePath(disabledModsDirectory)"
        :update-credential="updateCredential"
        @refresh="refreshRemoteMods"
        @download="downloadRemoteMod"
        @inspect="inspectRemoteMod"
        @close-details="closeRemoteDetails"
      />
      <ModSettingsPanel
        v-else
        class="mods__panel"
        :manager="manager"
        :mode="mode"
        :native-path="native ? nativePath : undefined"
        :available="available"
        :selected-entry="selectedEntry"
        :issue="assignmentIssue"
        :global-enabled="migotoSnapshot?.enabled"
        :preferences-read-only="preferencesReadOnly"
        :busy="busy"
        :library-busy="switching"
        :mods-directory="workspacePath(modsDirectory)"
        :shader-fixes-directory="workspacePath(shaderFixesDirectory)"
        :preferences="modPreferences"
        @update-preferences="updateModPreferences"
        @reset-preferences="restoreDefaults"
        @open-directory="native ? library.open() : openModFolder()"
      />
    </section>
  </div>
</template>

<style scoped>
/* 页面只有两层：左侧导航与右侧内容。内容区不再套边框容器，
   各个面板自带表面与分隔，避免出现框套框的多余层次。 */
.mods-page {
  --appearance-card: light-dark(#fff, #1a1c1e);
  --mod-selection: color-mix(in srgb, var(--appearance-accent) 13%, var(--appearance-card));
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
  grid-template-columns: clamp(12.5rem, 16.6vw, 15rem) minmax(0, 1fr);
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
  --page-inset: clamp(1rem, 2.45vw, 2.625rem);
  min-inline-size: 0;
  padding: 0 var(--page-inset) 2rem;
  overflow: auto;
  scrollbar-gutter: stable;
  scrollbar-width: thin;
}

.mods-page :deep(.btn-sm), .mods-page :deep(.select-sm) { font-size: .86rem; }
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
  flex: none;
  min-width: 0;
  animation: content-reveal 180ms var(--ease-enter) backwards;
}

@media (prefers-reduced-motion: reduce) {
  .mods__panel {
    animation: none;
  }
}

@media (max-width: 65rem) {
  .mods-page { grid-template-columns: 4.6rem minmax(0, 1fr); }
}
@media (max-width: 42rem) {
  .mods-page { grid-template-columns: minmax(0, 1fr); grid-template-rows: auto minmax(0, 1fr); }
}
</style>
