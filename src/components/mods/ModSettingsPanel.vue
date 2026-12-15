<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import MigotoDialog from '@/components/settings/migoto/MigotoDialog.vue'
import { deploymentStatus } from '@/features/mods/libraryModes'
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'
import SettingsSwitch from '@/components/settings/shared/SettingsSwitch.vue'
import type { MigotoMode } from '@/features/games/launch'
import type { ModManagerLink } from '@/features/mods/managers'
import ModPanelHeader from './ModPanelHeader.vue'
import { loaderVersion, migotoImporterLabel } from '@/features/games/migoto'
import { modPreferenceOptions } from '@/features/mods/model'
import type {
  GameModSummary,
  LocalModFilter,
  LocalModSort,
  ModPreferences,
} from '@/features/mods/model'

const props = defineProps<{
  manager: ModManagerLink
  mode?: MigotoMode
  nativePath?: string
  available: boolean
  selectedEntry?: GameModSummary
  issue?: string
  globalEnabled?: boolean
  busy: boolean
  libraryBusy: boolean
  modsDirectory: string
  shaderFixesDirectory: string
  preferences: ModPreferences & { canEdit: boolean }
  preferencesReadOnly: boolean
}>()

const emit = defineEmits<{
  updatePreferences: [patch: Partial<ModPreferences>]
  resetPreferences: []
  openDirectory: []
}>()

const t = useUiText()
const id = useId()

const resetDialog = useTemplateRef<InstanceType<typeof MigotoDialog>>('resetDialog')
const importer = computed(() => props.selectedEntry?.importer)
const directory = computed(() => props.nativePath ?? props.modsDirectory)
const assigned = computed(() => props.mode
  ? t('mods.settings.managing', { mode: migotoImporterLabel(props.mode, importer.value) })
  : t(props.issue ?? 'mods.settings.noGameSelected'))
// 一项已关闭的分配仍然能管理其库。全局开关关闭时不能宣称下次启动会加载。
const deploymentHint = computed(() => {
  if (!props.mode || !importer.value) return ''
  const version = loaderVersion(props.mode, importer.value)
  const library = t(props.nativePath !== undefined ? 'mods.settings.nativeHint' : 'mods.workspace.common')
  const state = props.globalEnabled === false ? 'mods.settings.globalDisabledHint'
    : props.selectedEntry?.migotoEnabled ? 'mods.workspace.active' : 'mods.workspace.inactive'
  return [library, version && `v${version}`, t(deploymentStatus(props.mode, importer.value)), t(state)].filter(Boolean).join(' · ')
})

const localSwitches = [
  { key: 'autoEnableOnImport', label: 'mods.settings.local.autoEnableImport', description: 'mods.settings.importHint' },
  { key: 'confirmBatchDisable', label: 'mods.settings.local.confirmBatch', description: 'mods.settings.confirmHint' },
] as const

function updateField<K extends keyof ModPreferences>(key: K, value: ModPreferences[K]) {
  emit('updatePreferences', { [key]: value })
}
</script>

<template>
  <div class="mod-settings-panel">
    <ModPanelHeader />

    <div class="setting-head">
      <h2 :id="id + '-game'">{{ t('mods.settings.gameHeading', { game: selectedEntry?.displayName ?? t('mods.overview.noGames') }) }}</h2>
      <span>{{ t('mods.settings.gameScope') }}</span>
    </div>
    <section class="settings game-settings" :aria-labelledby="id + '-game'">
      <div class="setting-line">
        <div>
          <strong>{{ assigned }}</strong>
          <p v-if="deploymentHint">{{ deploymentHint }}</p>
        </div>
        <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: manager.id, game: selectedEntry?.game.id } }">
          {{ t('mods.settings.openMigotoManager') }}<AppIcon name="external" />
        </NuxtLink>
      </div>
      <div v-if="mode" class="setting-line directory-list">
        <div>
          <strong>{{ t(nativePath !== undefined ? 'mods.workspace.native' : 'mods.settings.directory') }}</strong>
          <p><code dir="ltr">{{ directory || t('migoto.check.status.unknown') }}</code></p>
        </div>
        <button class="btn btn-sm" type="button" :disabled="libraryBusy || !available || !importer?.taskId || !directory"
          @click="emit('openDirectory')"><AppIcon name="folder" />{{ t('mods.settings.openDirectory') }}</button>
      </div>
    </section>

    <div class="setting-head">
      <h2 :id="id + '-common'">{{ t('mods.workspace.preferences') }}</h2>
      <span>{{ t('mods.settings.globalScope') }}</span>
      <button type="button" class="btn btn-sm btn-ghost reset" :disabled="busy || !preferences.canEdit" @click="resetDialog?.open()">
        <AppIcon name="refresh" />{{ t('mods.settings.resetDefaults') }}
      </button>
    </div>
    <p v-if="preferencesReadOnly" class="read-only" role="status">{{ t('dataRecovery.temporaryProfile') }}</p>
    <section class="settings local-preferences" :aria-labelledby="id + '-common'">
      <AppearanceRow :control="id + '-default-filter'" :label="t('mods.settings.local.defaultFilter')" :description="t('mods.settings.filterHint')">
        <select :id="id + '-default-filter'" class="select select-sm" :disabled="!preferences.canEdit" :value="preferences.defaultFilter"
          :aria-describedby="id + '-default-filter-hint'" @change="updateField('defaultFilter', ($event.target as HTMLSelectElement).value as LocalModFilter)">
          <option v-for="option in modPreferenceOptions.defaultFilter" :key="option" :value="option">{{ t('mods.local.filter.' + option) }}</option>
        </select>
      </AppearanceRow>
      <SettingsSwitch v-for="item in localSwitches" :key="item.key" :control="id + '-' + item.key" :label="t(item.label)"
        :disabled="!preferences.canEdit" :description="t(item.description)" :checked="preferences[item.key]" @change="updateField(item.key, $event)" />
    </section>

    <details class="advanced">
      <summary>{{ t('mods.settings.more') }}</summary>
      <div class="settings">
        <AppearanceRow :control="id + '-local-sort'" :label="t('mods.settings.local.sortOrder')">
          <select :id="id + '-local-sort'" class="select select-sm" :disabled="!preferences.canEdit" :value="preferences.localSort"
            @change="updateField('localSort', ($event.target as HTMLSelectElement).value as LocalModSort)">
            <option v-for="option in modPreferenceOptions.localSort" :key="option" :value="option">
              {{ t('mods.settings.local.sortBy' + option.charAt(0).toUpperCase() + option.slice(1)) }}
            </option>
          </select>
        </AppearanceRow>
        <SettingsSwitch :control="id + '-showModDetails'" :label="t('mods.settings.local.showDetails')" :disabled="!preferences.canEdit" :checked="preferences.showModDetails"
          @change="updateField('showModDetails', $event)" />
        <div v-if="shaderFixesDirectory" class="setting-line">
          <div><strong>{{ t('migoto.paths.shaderFixes') }}</strong><p><code dir="ltr">{{ shaderFixesDirectory }}</code></p></div>
        </div>
        <div class="setting-line links">
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'download-config' } }">
            {{ t('settings.navigation.downloads') }}<AppIcon name="external" />
          </NuxtLink>
        </div>
      </div>
    </details>

    <MigotoDialog ref="resetDialog" :title="t('mods.settings.resetTitle')" :confirm="t('mods.settings.resetDefaults')" @confirm="emit('resetPreferences')">
      {{ t('mods.settings.resetHint') }}
    </MigotoDialog>
  </div>
</template>

<style scoped>
/* 与审核样板一致，作用范围写在卡片外，控件与说明在同一行。 */
.mod-settings-panel { font-size: .875rem; line-height: 1.5; }
.setting-head { display: flex; align-items: center; flex-wrap: wrap; gap: .75rem; margin: 1.875rem 0 .8125rem; }
h2 { margin: 0; font-size: 1.0625rem; font-weight: 620; color: var(--appearance-accent); }
.read-only { margin: 0 0 .75rem; font-size: .8125rem; color: var(--appearance-muted); }
.setting-head span { font-size: .75rem; color: var(--appearance-muted); }
.settings {
  padding-inline: 1.375rem;
  background: var(--appearance-card);
  border: 1px solid var(--appearance-border);
  border-radius: .75rem;
}
.setting-line, .settings :deep(.appearance-row) {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: center;
  gap: 1rem;
  padding: 1.125rem 0;
  overflow-wrap: anywhere;
}
.settings > * + * { border-block-start: 1px solid var(--appearance-border); }
.setting-line strong, .settings :deep(label) { display: block; font-size: .875rem; line-height: 1.5; font-weight: 550; }
.setting-line p, .settings :deep(p) { margin: .3125rem 0 0; color: var(--appearance-muted); font-size: .8125rem; line-height: 1.7; }
code { font: inherit; }
.settings :deep(.appearance-row__control) { gap: .625rem; }
.settings .btn, .settings .select {
  width: auto;
  min-height: 2.3125rem;
  border: 1px solid var(--appearance-border);
  border-radius: .5rem;
  font-size: .8125rem;
}
.settings .btn:not(.btn-primary) { background: var(--appearance-card); color: var(--text); }
.settings .btn:not(.btn-primary):enabled:hover, .settings a:hover { background: var(--hover); }
.settings .btn-primary { border-color: transparent; }
.settings .select {
  min-height: 2.4375rem;
  min-width: 5.5rem;
  max-width: 100%;
  font-size: .875rem;
  background: var(--canvas);
  appearance: auto;
  padding: 0 .75rem;
}
.setting-head .reset {
  --btn-fg: var(--appearance-accent);
  margin-inline-start: auto;
  padding-inline: .5rem;
  font-size: .8125rem;
}
.reset svg { transform: scaleX(-1); }
.reset svg, .settings svg { inline-size: 1rem; block-size: 1rem; }
.advanced { margin-block-start: 1.875rem; }
summary { cursor: pointer; width: fit-content; margin-bottom: .75rem; color: var(--muted); }
.links { display: flex; flex-wrap: wrap; gap: .625rem; }
.links a { text-decoration: none; }

@container (max-width: 38rem) {
  .settings { padding-inline: .875rem; }
  .setting-line, .settings :deep(.appearance-row) { gap: .75rem; }
  .settings :deep(p) { font-size: .75rem; }
  .setting-line:not(.links), .settings :deep(.appearance-row:not(:has([role=switch]))) {
    grid-template-columns: minmax(0, 1fr);
    justify-items: start;
  }
  .settings :deep(.appearance-row__control) { max-width: 100%; }
}
@container (max-width: 25rem) {
  .setting-head span { display: none; }
}
</style>
