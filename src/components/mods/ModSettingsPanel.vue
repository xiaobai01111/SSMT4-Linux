<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/toggle.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import MigotoEnableDialog from '@/components/games/MigotoEnableDialog.vue'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'
import SettingsSwitch from '@/components/settings/shared/SettingsSwitch.vue'
import type { GameInstallStatus } from '@/desktop/bridge'
import type { MigotoMode } from '@/features/games/launch'
import type { GameProfile } from '@/features/games/profile'
import { migotoImporterLabel, migotoTargetIssue } from '@/features/games/migoto'
import type {
  GameModSummary,
  LocalModFilter,
  LocalModSort,
  ModPreferences,
} from '@/features/mods/model'

const props = defineProps<{
  available: boolean
  selectedEntry?: GameModSummary
  profile?: GameProfile
  installStatus: GameInstallStatus | null
  installReading: boolean
  globalEnabled: boolean
  modsDirectory: string
  shaderFixesDirectory: string
  preferences: ModPreferences
  togglingGameMigoto: boolean
}>()

const emit = defineEmits<{
  toggleGameMigoto: [enabled: boolean, mode?: MigotoMode]
  updatePreferences: [patch: Partial<ModPreferences>]
  resetPreferences: []
}>()

const t = useUiText()
const id = useId()

const targetIssue = computed(() => {
  if (props.selectedEntry?.runtimeMode === 'native') return 'game.launch.migotoUnavailable'
  return migotoTargetIssue(props.installStatus?.installed, props.installStatus?.imported, props.selectedEntry?.importer?.taskId)
})
const hasImporter = computed(() => Boolean(props.selectedEntry?.importer))
const canToggleGame = computed(() => {
  if (!props.selectedEntry || !props.profile || props.togglingGameMigoto || props.installReading) return false
  if (props.selectedEntry.migotoEnabled) return true
  return hasImporter.value && (!props.available || !targetIssue.value)
})

const toggleHint = computed(() => {
  if (!props.selectedEntry) return t('mods.settings.noGameSelected')
  if (props.available && targetIssue.value) return t(targetIssue.value)
  if (!hasImporter.value) return t('game.launch.migotoUnsupported')
  const hint = props.globalEnabled ? '' : t('mods.settings.globalDisabledHint')
  const installed = props.installStatus?.installed
  if (!props.available || !(installed?.entryInPrefix || installed?.prefixLauncher)) return hint
  const publisherHint = t('game.launch.prefixLauncher.migoto')
  return hint ? `${hint} ${publisherHint}` : publisherHint
})

const localSwitches = [
  { key: 'showModDetails', label: 'mods.settings.local.showDetails' },
  { key: 'autoEnableOnImport', label: 'mods.settings.local.autoEnableImport' },
  { key: 'confirmBatchDisable', label: 'mods.settings.local.confirmBatch' },
] as const

const enabling = ref(false)
watch([() => props.selectedEntry?.game.id, () => props.selectedEntry?.importer?.taskId, canToggleGame], () => { enabling.value = false })

function onToggleChange(event: Event) {
  if (!props.selectedEntry) return
  const input = event.currentTarget as HTMLInputElement
  const desired = input.checked
  input.checked = props.selectedEntry.migotoEnabled
  if (desired && canToggleGame.value) enabling.value = true
  else if (!desired) emit('toggleGameMigoto', false)
}

function enableMigoto(mode: MigotoMode) {
  if (canToggleGame.value) emit('toggleGameMigoto', true, mode)
}

function updateField<K extends keyof ModPreferences>(key: K, value: ModPreferences[K]) {
  emit('updatePreferences', { [key]: value })
}
</script>

<template>
  <div class="mod-settings-panel">
    <header class="mod-settings-head">
      <h2>{{ t('mods.settings.title') }}</h2>
      <button type="button" class="btn btn-sm btn-ghost" @click="emit('resetPreferences')">
        <AppIcon name="refresh" />
        {{ t('mods.settings.resetDefaults') }}
      </button>
    </header>

    <section class="card card-border game-setting" :aria-labelledby="`${id}-game-setting`">
      <div class="game-toggle-identity">
        <GameIcon v-if="selectedEntry" :game="selectedEntry.game" class="game-toggle-icon" />
        <div>
          <h3 :id="`${id}-game-setting`">{{ t('mods.settings.currentGameTitle') }}</h3>
          <label :for="`${id}-switch`">{{ selectedEntry?.displayName ?? t('mods.overview.noGames') }}</label>
          <p v-if="toggleHint" :id="`${id}-switch-hint`" class="game-toggle-hint">{{ toggleHint }}</p>
        </div>
      </div>
      <div class="game-toggle-control">
        <span v-if="selectedEntry" class="badge badge-sm" :class="selectedEntry.migotoEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
          {{ t(selectedEntry.migotoEnabled ? 'mods.sidebar.gameEnabled' : 'mods.sidebar.gameDisabled') }}
          <template v-if="selectedEntry.migotoEnabled && profile"> · {{ migotoImporterLabel(profile.launch.migotoMode, selectedEntry.importer) }}</template>
        </span>
        <span v-if="togglingGameMigoto" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <input
          :id="`${id}-switch`" type="checkbox" role="switch" class="toggle toggle-sm"
          :checked="Boolean(selectedEntry?.migotoEnabled)" :disabled="!canToggleGame"
          :aria-describedby="toggleHint ? `${id}-switch-hint` : undefined" @change="onToggleChange"
        />
      </div>
    </section>
    <MigotoEnableDialog v-if="enabling && canToggleGame && selectedEntry?.importer && profile" :game-id="selectedEntry.game.id" :profile="profile"
      :importer="selectedEntry.importer" @confirm="enableMigoto" @closed="enabling = false" />

    <div class="preference-panels">
      <AppearanceGroup class="local-preferences" :title="t('mods.settings.local.title')">
        <AppearanceRow :control="`${id}-default-filter`" :label="t('mods.settings.local.defaultFilter')">
          <select
            :id="`${id}-default-filter`"
            class="select select-sm settings-select"
            :value="preferences.defaultFilter"
            @change="updateField('defaultFilter', ($event.currentTarget as HTMLSelectElement).value as LocalModFilter)"
          >
            <option value="all">{{ t('mods.local.filter.all') }}</option>
            <option value="enabled">{{ t('mods.local.filter.enabled') }}</option>
            <option value="disabled">{{ t('mods.local.filter.disabled') }}</option>
          </select>
        </AppearanceRow>
        <AppearanceRow :control="`${id}-local-sort`" :label="t('mods.settings.local.sortOrder')">
          <select
            :id="`${id}-local-sort`"
            class="select select-sm settings-select"
            :value="preferences.localSort"
            @change="updateField('localSort', ($event.currentTarget as HTMLSelectElement).value as LocalModSort)"
          >
            <option value="status">{{ t('mods.settings.local.sortByStatus') }}</option>
            <option value="name">{{ t('mods.settings.local.sortByName') }}</option>
          </select>
        </AppearanceRow>
        <SettingsSwitch
          v-for="item in localSwitches"
          :key="item.key"
          :control="`${id}-${item.key}`"
          :label="t(item.label)"
          :checked="preferences[item.key]"
          @change="updateField(item.key, $event)"
        />
      </AppearanceGroup>

      <AppearanceGroup :title="t('mods.settings.remote.title')">
        <dl v-if="modsDirectory || shaderFixesDirectory" class="directory-list">
          <div v-if="modsDirectory" class="directory">
            <dt><AppIcon name="folder" />{{ t('migoto.paths.mods') }}</dt>
            <dd><code dir="ltr">{{ modsDirectory }}</code></dd>
          </div>
          <div v-if="shaderFixesDirectory" class="directory">
            <dt><AppIcon name="folder" />{{ t('migoto.paths.shaderFixes') }}</dt>
            <dd><code dir="ltr">{{ shaderFixesDirectory }}</code></dd>
          </div>
        </dl>
        <div class="section-links">
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'download-config' } }">
            {{ t('settings.navigation.downloads') }}
            <AppIcon name="external" />
          </NuxtLink>
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: '3dmigoto' } }">
            {{ t('mods.settings.openMigotoManager') }}
            <AppIcon name="external" />
          </NuxtLink>
        </div>
      </AppearanceGroup>
    </div>
  </div>
</template>

<style scoped>
.mod-settings-panel,
.preference-panels {
  display: grid;
  gap: clamp(0.875rem, 1.5vw, 1.25rem);
  min-inline-size: 0;
}

.mod-settings-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 1rem;
}

.mod-settings-head h2 {
  margin: 0;
  font-size: clamp(1.125rem, 1.6vw, 1.5rem);
  line-height: 1.35;
}

.mod-settings-head svg,
.directory svg,
.section-links svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.game-setting {
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.875rem 1.25rem;
  padding: 1rem var(--group-inset);
  border-color: color-mix(in srgb, var(--appearance-accent) 30%, var(--appearance-border));
  background: linear-gradient(110deg, color-mix(in srgb, var(--appearance-accent) 9%, var(--appearance-card)), var(--appearance-card) 65%);
}

.game-toggle-identity {
  display: flex;
  flex: 1 1 min(100%, 17rem);
  align-items: center;
  gap: 0.75rem;
  min-inline-size: 0;
  overflow-wrap: anywhere;
}

.game-toggle-identity h3 {
  margin: 0;
  color: var(--appearance-accent);
  font-size: 0.8125rem;
  font-weight: 650;
}

.game-toggle-identity label {
  display: block;
  margin-block-start: 0.125rem;
  font-size: 1.125rem;
  font-weight: 650;
}

.game-toggle-hint {
  max-inline-size: 65ch;
  margin: 0.25rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.game-toggle-icon {
  inline-size: clamp(2.25rem, 4vw, 3rem);
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
}

.game-toggle-control {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  max-inline-size: 100%;
  padding: 0.4375rem 0.625rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

.game-toggle-control .badge {
  flex-shrink: 1;
  block-size: auto;
  min-block-size: 1.25rem;
  border-radius: 1rem;
  overflow-wrap: anywhere;
}

.game-toggle-control .toggle {
  --radius-selector: 1rem;
  margin: 0;
}

.game-toggle-control .toggle:checked { --input-color: var(--appearance-accent); }

/* 按偏好卡片的宽度排列表单，双栏时也为较长的排序选项留出空间。 */
.local-preferences { container-type: inline-size; }
.local-preferences :deep(.appearance-row) { padding-block: 0.6875rem; }

@container (min-width: 28rem) {
  .local-preferences :deep(.appearance-row:has(select)) {
    grid-template-columns: minmax(0, 1fr) clamp(15.5rem, 46%, 18rem);
  }
}
.local-preferences :deep(.appearance-row + .appearance-row) {
  border-block-start: 1px solid color-mix(in srgb, var(--appearance-border) 65%, transparent);
}

.settings-select {
  inline-size: 100%;
  min-inline-size: 0;
  border-color: var(--appearance-border);
  background-color: var(--color-base-200);
}

.directory-list {
  display: grid;
  gap: 0.625rem;
  margin: 0;
  padding-block-start: 0.625rem;
}

.directory {
  min-inline-size: 0;
  padding: 0.625rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.directory dt {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  font-size: 0.875rem;
  font-weight: 600;
}

.directory dt svg { color: var(--appearance-accent); }

.directory dd {
  margin: 0.25rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.section-links {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  padding-block: 0.625rem;
}

.section-links a {
  max-inline-size: 100%;
  min-block-size: 2rem;
  block-size: auto;
  padding-block: 0.25rem;
  text-decoration: none;
}

/* 偏好与目录上下堆叠：右栏只有两个目录和两个入口，拆成双栏会在其下方留下大片空白。 */
.directory-list {
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 20rem), 1fr));
}
</style>
