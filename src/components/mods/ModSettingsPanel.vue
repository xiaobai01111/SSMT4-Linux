<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameIcon from '@/components/games/GameIcon.vue'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'
import SettingsSwitch from '@/components/settings/shared/SettingsSwitch.vue'
import type { GameInstallStatus } from '@/desktop/bridge'
import { migotoTargetIssue } from '@/features/games/migoto'
import type {
  GameModSummary,
  LocalModFilter,
  LocalModSort,
  ModPreferences,
} from '@/features/mods/model'

const props = defineProps<{
  available: boolean
  selectedEntry?: GameModSummary
  installStatus: GameInstallStatus | null
  installReading: boolean
  globalEnabled: boolean
  modsDirectory: string
  shaderFixesDirectory: string
  preferences: ModPreferences
  togglingGameMigoto: boolean
}>()

const emit = defineEmits<{
  toggleGameMigoto: [enabled: boolean]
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
  if (!props.selectedEntry || props.togglingGameMigoto || props.installReading) return false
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

function onToggleChange(event: Event) {
  if (!props.selectedEntry) return
  const input = event.currentTarget as HTMLInputElement
  const desired = input.checked
  input.checked = props.selectedEntry.migotoEnabled
  emit('toggleGameMigoto', desired)
}

function updateField<K extends keyof ModPreferences>(key: K, value: ModPreferences[K]) {
  emit('updatePreferences', { [key]: value })
}
</script>

<template>
  <div class="mod-settings-panel">
    <header class="mod-settings-head">
      <h2 class="mod-settings-title">{{ t('mods.settings.title') }}</h2>
      <button type="button" class="btn btn-sm" @click="emit('resetPreferences')">
        <AppIcon name="refresh" />
        {{ t('mods.settings.resetDefaults') }}
      </button>
    </header>

    <AppearanceGroup :title="t('mods.settings.currentGameTitle')">
      <AppearanceRow
        :control="`${id}-switch`"
        :label="selectedEntry?.displayName ?? t('mods.overview.noGames')"
        :description="toggleHint"
      >
        <div class="game-toggle-control">
          <GameIcon v-if="selectedEntry" :game="selectedEntry.game" class="game-toggle-icon" />
          <span
            v-if="selectedEntry"
            class="badge badge-sm"
            :class="selectedEntry.migotoEnabled ? 'badge-soft badge-success' : 'badge-ghost'"
          >
            {{ t(selectedEntry.migotoEnabled ? 'mods.sidebar.gameEnabled' : 'mods.sidebar.gameDisabled') }}
          </span>
          <span v-if="togglingGameMigoto" class="loading loading-spinner loading-xs" aria-hidden="true" />
          <input
            :id="`${id}-switch`"
            type="checkbox"
            role="switch"
            class="appearance-switch"
            :checked="Boolean(selectedEntry?.migotoEnabled)"
            :disabled="!canToggleGame"
            :aria-describedby="toggleHint ? `${id}-switch-hint` : undefined"
            @change="onToggleChange"
          />
        </div>
      </AppearanceRow>
    </AppearanceGroup>

    <AppearanceGroup :title="t('mods.settings.local.title')">
      <AppearanceRow
        :control="`${id}-default-filter`"
        :label="t('mods.settings.local.defaultFilter')"
      >
        <select
          :id="`${id}-default-filter`"
          class="settings-select"
          :value="preferences.defaultFilter"
          @change="updateField('defaultFilter', ($event.currentTarget as HTMLSelectElement).value as LocalModFilter)"
        >
          <option value="all">{{ t('mods.local.filter.all') }}</option>
          <option value="enabled">{{ t('mods.local.filter.enabled') }}</option>
          <option value="disabled">{{ t('mods.local.filter.disabled') }}</option>
        </select>
      </AppearanceRow>

      <AppearanceRow
        :control="`${id}-local-sort`"
        :label="t('mods.settings.local.sortOrder')"
      >
        <select
          :id="`${id}-local-sort`"
          class="settings-select"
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
      <div class="group-stack">
        <div v-if="modsDirectory" class="path-row">
          <span class="path-row__label">{{ t('migoto.paths.mods') }}</span>
          <code class="technical path-value" dir="ltr">{{ modsDirectory }}</code>
        </div>
        <div v-if="shaderFixesDirectory" class="path-row">
          <span class="path-row__label">{{ t('migoto.paths.shaderFixes') }}</span>
          <code class="technical path-value" dir="ltr">{{ shaderFixesDirectory }}</code>
        </div>
        <div class="section-links">
          <NuxtLink class="btn btn-xs" :to="{ name: 'settings', query: { section: 'download-config' } }">
            {{ t('settings.navigation.downloads') }}
            <AppIcon name="external" />
          </NuxtLink>
          <NuxtLink class="btn btn-xs" :to="{ name: 'settings', query: { section: '3dmigoto' } }">
            {{ t('mods.settings.openMigotoManager') }}
            <AppIcon name="external" />
          </NuxtLink>
        </div>
      </div>
    </AppearanceGroup>
  </div>
</template>

<style scoped>
/* 直接复用 SettingsForm / AppearanceGroup / SettingsSwitch 的间距、边框与开关样式。 */
.mod-settings-panel {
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
  padding-block-end: 0.75rem;
  border-block-end: 1px solid var(--appearance-border);
}

.mod-settings-title {
  margin: 0;
  font-size: clamp(1.125rem, 1.5vw, 1.375rem);
  line-height: 1.35;
}

.mod-settings-head svg,
.section-links svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.game-toggle-control {
  display: flex;
  align-items: center;
  gap: 0.5625rem;
}

.game-toggle-icon {
  inline-size: 1.625rem;
  block-size: 1.625rem;
  border-radius: 0.375rem;
}

/* 与 SettingsSwitch 中的外观开关保持统一尺寸与明暗对比色。 */
.appearance-switch {
  display: flex;
  align-items: center;
  flex: none;
  inline-size: 2.5rem;
  block-size: 1.375rem;
  margin: 0;
  padding: 2px;
  appearance: none;
  border: 1px solid var(--appearance-muted);
  border-radius: 2rem;
  background: light-dark(#e2e4e8, #35383d);
  cursor: pointer;
}

.appearance-switch::before {
  inline-size: 1rem;
  block-size: 1rem;
  border-radius: 50%;
  background: var(--appearance-muted);
  content: '';
}

.appearance-switch:checked {
  justify-content: flex-end;
  border-color: transparent;
  background: light-dark(#303540, #e5e9f1);
}

.appearance-switch:checked::before {
  background: light-dark(#fff, #14171a);
}

.appearance-switch:disabled {
  opacity: 0.34;
  cursor: default;
}

.appearance-switch:focus-visible {
  outline: 2px solid var(--appearance-accent);
  outline-offset: 3px;
}

.settings-select {
  inline-size: 100%;
  min-inline-size: 0;
  padding: 0.4375rem 0.625rem;
  border: 1px solid var(--surface-border);
  border-radius: 0.5rem;
  background: var(--canvas);
  color: var(--text);
  font-size: 0.875rem;
}

.group-stack {
  display: grid;
  gap: 0.5rem;
  padding-block: 0.5rem 0.75rem;
}

.path-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 1rem;
  padding-block: 0.5rem;
  border-block-end: 1px solid color-mix(in srgb, var(--appearance-border) 60%, transparent);
}

.path-row__label {
  font-size: 0.875rem;
  font-weight: 550;
}

.path-value {
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.section-links {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.section-links a {
  text-decoration: none;
}

.technical {
  font-family: ui-monospace, monospace;
}
</style>
