<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/checkbox.css'
import 'daisyui/components/input.css'
import 'daisyui/components/select.css'
import 'daisyui/components/list.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { ModAction, ModOperation, ModWorkspace } from '@/features/mods/migoto'
import {
  applyLocalModFolderState,
  filterLocalMods,
  resolveModCategoryLabel,
  resolveModFolderPath,
  type GameModSummary,
  type LocalModEntry,
  type LocalModFilter,
  type ModPreferences,
} from '@/features/mods/model'
import { createPreviewLocalMods } from '@/features/mods/preview'
import { formatBytes } from '@/features/downloads/jobs'

import ModPanelHeader from './ModPanelHeader.vue'
import ModFilters from './ModFilters.vue'
import ModImportActions from './ModImportActions.vue'
import ModLayoutSwitch from './ModLayoutSwitch.vue'
import ModItemActions from './ModItemActions.vue'

const layout = defineModel<'grid' | 'list'>('layout', { required: true })
defineOptions({ inheritAttrs: false })
const props = defineProps<{
  workspace?: ModWorkspace
  issue?: string
  available: boolean
  selectedEntry?: GameModSummary
  mods: LocalModEntry[]
  modsDirectory: string
  disabledModsDirectory: string
  shaderFixesDirectory: string
  preferences: ModPreferences & { canImportFolder: boolean }
  busy: boolean
  blocked: boolean
}>()

const emit = defineEmits<{
  change: [operation: Exclude<ModOperation, { kind: 'list' }>]
  refresh: []
  openFolder: [entry?: LocalModEntry]
}>()

const t = useUiText()
const id = useId()

const query = ref('')
const category = ref('')
const statusFilter = ref<LocalModFilter>(props.preferences.defaultFilter)
const selectedIds = ref<string[]>([])
const previewMode = ref(false)
const previewMods = ref<LocalModEntry[]>([])
const dialog = useTemplateRef<HTMLDialogElement>('confirm')
const confirmation = shallowRef<{
  action: 'disable' | 'uninstall'
  entries: Pick<LocalModEntry, 'id' | 'name' | 'relativePath'>[]
}>()

const effectiveMods = computed(() => props.blocked ? [] : props.mods.length ? props.mods : previewMode.value ? previewMods.value : [])
// 普通目录不一定有分类元数据，只提供当前清单实际包含的分类。
const categories = computed(() => [...new Set(effectiveMods.value.flatMap(entry => entry.category ? [entry.category] : []))])
watch(categories, values => {
  if (!values.includes(category.value)) category.value = ''
})
const categorized = computed(() => category.value
  ? effectiveMods.value.filter(entry => entry.category === category.value)
  : effectiveMods.value)
const matching = computed(() => filterLocalMods(categorized.value, {
  query: query.value,
  filter: 'all',
  sort: props.preferences.localSort,
}))
const filteredMods = computed(() => matching.value.filter(entry => statusFilter.value === 'all'
  || entry.enabled === (statusFilter.value === 'enabled')))
const selectedSet = computed(() => new Set(selectedIds.value))
const actionableById = computed(() => new Map(effectiveMods.value
  .filter(entry => entry.actionable !== false).map(entry => [entry.id, entry])))
const selectable = computed(() => filteredMods.value.filter(entry => entry.actionable !== false))
const allFilteredSelected = computed(() => selectable.value.length > 0
  && selectable.value.every(entry => selectedSet.value.has(entry.id)))
const hasLocalBridge = computed(() => props.available && !props.issue && Boolean(props.selectedEntry?.importer?.taskId))
const canOperate = computed(() => !props.busy && !props.blocked && (hasLocalBridge.value || previewMode.value))
const showNoticeStrip = computed(() => previewMode.value || !hasLocalBridge.value)
const canOpenFolder = computed(() => !props.busy && hasLocalBridge.value)
const canConfirm = computed(() => canOperate.value && (confirmation.value?.entries.every(target => {
  const current = actionableById.value.get(target.id)
  return current?.name === target.name && current.relativePath === target.relativePath
}) ?? false))

watch(() => props.preferences.defaultFilter, next => {
  statusFilter.value = next
})

// 安装任务变化也要清空草稿，不能把旧安装的选择带到同一游戏的新目录。
watch([() => props.selectedEntry?.game.id, () => props.selectedEntry?.importer?.taskId, () => props.modsDirectory], () => {
  selectedIds.value = []
  query.value = ''
  statusFilter.value = props.preferences.defaultFilter
  category.value = ''
  previewMode.value = false
  previewMods.value = []
  closeConfirmation()
}, { flush: 'sync' })

watch(() => props.mods, entries => {
  if (entries.length && previewMode.value) togglePreview()
  selectedIds.value = selectedIds.value.filter(modId => actionableById.value.has(modId))
})

function togglePreview() {
  closeConfirmation()
  if (previewMode.value) {
    previewMode.value = false
    previewMods.value = []
    selectedIds.value = []
    return
  }
  previewMods.value = createPreviewLocalMods(props.selectedEntry, props.workspace)
  previewMode.value = true
  selectedIds.value = []
}

function change(action: ModAction, ids: string[]) {
  if (!canOperate.value || !ids.length) return
  if (previewMode.value) {
    if (action === 'uninstall') {
      const removed = new Set(ids)
      previewMods.value = previewMods.value.filter(entry => !removed.has(entry.id))
      selectedIds.value = selectedIds.value.filter(modId => !removed.has(modId))
      return
    }
    previewMods.value = applyLocalModFolderState(previewMods.value, ids, action === 'enable')
    return
  }
  emit('change', { kind: 'change', action, ids: [...ids] })
}

function requestConfirmation(action: 'disable' | 'uninstall', ids: string[]) {
  if (!canOperate.value || !ids.length || !dialog.value || dialog.value.open) return
  const entries = []
  for (const modId of ids) {
    const entry = actionableById.value.get(modId)
    if (!entry) return
    // 确认内容和提交 ID 都来自同一份快照，与之后的筛选和勾选无关。
    entries.push({ id: entry.id, name: entry.name, relativePath: entry.relativePath })
  }
  confirmation.value = { action, entries }
  dialog.value.showModal()
}

function closeConfirmation() {
  confirmation.value = undefined
  if (dialog.value?.open) dialog.value.close()
}

function commitChange() {
  const request = confirmation.value
  if (!dialog.value?.open || !canConfirm.value || !request) return
  closeConfirmation()
  change(request.action, request.entries.map(entry => entry.id))
}

function openEntryFolder(entry?: LocalModEntry) {
  if (!canOpenFolder.value || (entry && previewMode.value)) return
  emit('openFolder', entry)
}

function folderTooltip(entry?: LocalModEntry): string {
  if (entry && previewMode.value) return t('mods.local.previewFolderUnavailable')
  const relativePath = entry?.actionable === false
    ? entry.relativePath.slice(0, entry.relativePath.lastIndexOf('/'))
    : entry?.relativePath
  const path = resolveModFolderPath(props.modsDirectory, relativePath)
  return path ? `${t('mods.local.actionOpenFolder')} · ${path}` : t('mods.local.actionOpenFolder')
}

function metadata(entry: LocalModEntry) {
  const category = entry.category && resolveModCategoryLabel(entry.category, t)
  const details = props.preferences.showModDetails ? [entry.author, entry.size && formatBytes(entry.size), entry.updatedAt] : []
  return [entry.actionable === false && t('mods.local.looseIni'), category, entry.version, ...details].filter(Boolean).join(' · ')
}

function toggleAllVisible(event: Event) {
  const checked = (event.currentTarget as HTMLInputElement).checked
  selectedIds.value = checked ? selectable.value.map(entry => entry.id) : []
}

function toggleSelection(modId: string) {
  selectedIds.value = selectedSet.value.has(modId)
    ? selectedIds.value.filter(item => item !== modId)
    : [...selectedIds.value, modId]
}
</script>

<template>
  <section v-bind="$attrs" class="local-mods" :aria-label="t('mods.local.title')">
    <ModPanelHeader>
      <button type="button" class="btn btn-sm btn-square" :disabled="busy || !hasLocalBridge" :aria-label="t('mods.actions.refresh')"
        :title="t('mods.actions.refresh')" @click="emit('refresh')"><AppIcon name="refresh" /></button>
      <ModImportActions :can-open="canOpenFolder" :can-import="!busy && hasLocalBridge"
        :folder-blocked="!preferences.canImportFolder" :folder-title="folderTooltip()"
        @open="openEntryFolder()" @folder="emit('change', { kind: 'import' })"
        @archive="emit('change', { kind: 'import-archive' })" />
    </ModPanelHeader>

    <div class="toolbar">
      <ModFilters v-model="statusFilter" :entries="matching" :blocked="blocked" />
      <label class="input input-sm toolbar-search">
        <AppIcon name="search" />
        <input
          v-model="query"
          type="search"
          :aria-label="t('mods.local.searchPlaceholder')"
          :placeholder="t('mods.local.searchPlaceholder')"
        />
      </label>

      <select v-if="categories.length" v-model="category" class="select select-sm category-filter" :aria-label="t('mods.remote.category')">
        <option value="">{{ t('mods.remote.categories.all') }}</option>
        <option v-for="item in categories" :key="item" :value="item">{{ resolveModCategoryLabel(item, t) }}</option>
      </select>
      <label class="list-select-all" :title="t('mods.local.selectAll')">
        <input
          type="checkbox"
          class="checkbox checkbox-sm"
          :checked="allFilteredSelected"
          :disabled="!selectable.length"
          :aria-label="t('mods.local.selectAll')"
          @change="toggleAllVisible"
        />
      </label>
      <ModLayoutSwitch v-model="layout" />
    </div>
    <div v-show="selectedIds.length" class="batch-actions">
      <span>{{ t('mods.workspace.selected', { count: selectedIds.length }) }}</span>
      <button type="button" class="btn btn-sm btn-ghost" @click="selectedIds = []">{{ t('game.common.cancel') }}</button>
      <button type="button" class="btn btn-sm" :disabled="!canOperate || !selectedIds.length" @click="change('enable', selectedIds)">
        {{ t('mods.local.enableSelected') }}
      </button>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="!canOperate || !selectedIds.length"
        @click="preferences.confirmBatchDisable ? requestConfirmation('disable', selectedIds) : change('disable', selectedIds)"
      >
        {{ t('mods.local.disableSelected') }}
      </button>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="!canOperate || !selectedIds.length"
        @click="requestConfirmation('uninstall', selectedIds)"
      >
        {{ t('mods.local.uninstallSelected') }}
      </button>
    </div>

    <div v-if="showNoticeStrip" class="notice-strip">
      <div v-if="!available && !previewMode" role="status" class="alert alert-soft alert-info">
        <span>{{ t('mods.desktopOnly') }}</span>
        <button type="button" class="btn btn-sm" @click="togglePreview">{{ t('mods.local.previewStart') }}</button>
      </div>
      <template v-else-if="available">
        <div v-if="!selectedEntry" role="status" class="alert alert-soft alert-info">
          <span>{{ t('mods.local.noGames') }}</span>
        </div>
        <div v-else-if="issue || !selectedEntry.importer" role="status" class="alert alert-soft alert-warning">
          <span>{{ issue && issue !== 'mods.sidebar.noImporter' ? t(issue) : t('mods.local.noImporter', { game: selectedEntry.displayName }) }}</span>
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'mod-management', game: selectedEntry.game.id } }">
            {{ t('mods.settings.openMigotoManager') }}
          </NuxtLink>
        </div>
        <div v-else-if="!selectedEntry.importer.taskId" role="status" class="alert alert-soft alert-info">
          <span>{{ t('mods.local.notInstalled', { game: selectedEntry.displayName }) }}</span>
          <NuxtLink class="btn btn-sm" :to="{ name: 'library' }">{{ t('app.navigation.gameLibrary') }}</NuxtLink>
        </div>
      </template>

      <div v-if="previewMode" role="status" class="alert alert-soft alert-info">
        <span>{{ t('mods.local.previewNotice') }}</span>
        <button type="button" class="btn btn-sm" @click="togglePreview">{{ t('mods.local.previewExit') }}</button>
      </div>
    </div>

    <ul v-if="filteredMods.length" class="mod-list" :data-layout="layout">
      <li v-for="entry in filteredMods" :key="entry.id" class="mod-row" :class="{ selected: selectedSet.has(entry.id) }">
        <input
          type="checkbox"
          class="checkbox checkbox-sm"
          :checked="selectedSet.has(entry.id)"
          :disabled="entry.actionable === false"
          :aria-label="entry.name"
          @change="toggleSelection(entry.id)"
        />
        <span class="artwork" :class="{ loaded: entry.enabled }" aria-hidden="true">
          <AppIcon :name="entry.actionable === false ? 'settings' : 'folder'" />
        </span>
        <div class="identity">
          <strong class="mod-name" :title="entry.name">{{ entry.name }}</strong>
          <p class="mod-meta" :title="metadata(entry)">{{ metadata(entry) }}</p>
          <code v-if="preferences.showModDetails" class="mod-path technical" dir="ltr" :title="entry.relativePath">{{ entry.relativePath }}</code>
        </div>
        <ModItemActions :name="entry.name" :enabled="entry.enabled" :disabled="!canOperate || entry.actionable === false"
          @toggle="change(entry.enabled ? 'disable' : 'enable', [entry.id])">
          <button
            type="button"
            class="btn btn-xs btn-ghost"
            :disabled="!canOpenFolder || previewMode"
            :title="folderTooltip(entry)"
            @click="openEntryFolder(entry)"
          >
            {{ t('mods.local.actionOpenFolder') }}
          </button>
          <button
            type="button"
            class="btn btn-xs btn-ghost"
            :disabled="!canOperate || entry.actionable === false"
            @click="requestConfirmation('uninstall', [entry.id])"
          >
            {{ t('mods.local.actionUninstall') }}
          </button>
        </ModItemActions>
      </li>
    </ul>

    <div v-else-if="!issue || !available" class="empty-state">
      <AppIcon name="folder" class="empty-state__icon" aria-hidden="true" />
      <h3>{{ t(blocked ? 'mods.local.unavailable' : effectiveMods.length ? 'mods.local.noMatches' : 'mods.local.emptyTitle') }}</h3>
      <p v-if="!blocked && !effectiveMods.length && hasLocalBridge && !previewMode">{{ t('mods.local.emptyHint') }}</p>
      <div v-if="!blocked && available && !effectiveMods.length && !previewMode" class="empty-actions">
        <button type="button" class="btn btn-sm" @click="togglePreview">{{ t('mods.local.previewStart') }}</button>
      </div>
      <div v-if="!blocked && !effectiveMods.length && !previewMode && modsDirectory" class="path-grid">
        <div v-if="modsDirectory" class="path-tile">
          <span class="path-label">{{ t('migoto.paths.mods') }}</span>
          <code class="technical" dir="ltr">{{ modsDirectory }}</code>
        </div>
        <div v-if="disabledModsDirectory" class="path-tile">
          <span class="path-label">{{ t('mods.local.disabledDirectory') }}</span>
          <code class="technical" dir="ltr">{{ disabledModsDirectory }}</code>
        </div>
        <div v-if="shaderFixesDirectory" class="path-tile">
          <span class="path-label">{{ t('migoto.paths.shaderFixes') }}</span>
          <code class="technical" dir="ltr">{{ shaderFixesDirectory }}</code>
        </div>
      </div>
    </div>
  </section>

  <dialog
    ref="confirm"
    class="modal"
    :aria-labelledby="`${id}-confirm`"
    :aria-describedby="`${id}-confirm-message`"
    @close="!dialog?.open && (confirmation = undefined)"
  >
    <div class="modal-box">
      <h3 :id="`${id}-confirm`" class="modal-title">
        {{ t(confirmation?.action === 'uninstall' ? 'mods.local.actionUninstall' : 'mods.local.disableSelected') }}
      </h3>
      <p :id="`${id}-confirm-message`">
        {{ t(confirmation?.action === 'uninstall' ? 'mods.local.uninstallConfirm' : 'mods.local.disableConfirm',
          { count: confirmation?.entries.length ?? 0 }) }}
      </p>
      <ul v-if="confirmation" class="list mt-3">
        <li v-for="entry in confirmation.entries" :key="entry.id" class="list-row">
          <div class="list-col-grow mod-path">
            <strong>{{ entry.name }}</strong>
            <code class="technical block" dir="ltr">{{ entry.relativePath }}</code>
          </div>
        </li>
      </ul>
      <form method="dialog" class="modal-action">
        <button class="btn btn-sm" autofocus>{{ t('game.common.cancel') }}</button>
        <button
          type="button"
          class="btn btn-sm"
          :class="{ 'btn-error': confirmation?.action === 'uninstall' }"
          :disabled="!canConfirm"
          @click="commitChange"
        >
          {{ t('mods.local.confirm') }}
        </button>
      </form>
    </div>
  </dialog>
</template>

<style scoped src="./ModLibrary.css"></style>
<style scoped>
.notice-strip { display: grid; gap: .5rem; margin-bottom: 1rem; }
.list-select-all { display: grid; place-items: center; width: 2.25rem; height: 2.25rem; background: var(--appearance-card);
  border: 1px solid var(--appearance-border); border-radius: var(--radius-field); cursor: pointer; }
.batch-actions { font-size: .83rem; padding: .5rem; border-radius: var(--radius-field); background: var(--mod-selection); }
.mod-row.selected { border-color: var(--appearance-accent); }
.mod-row .loaded { color: var(--appearance-accent); background: var(--mod-selection); }
[data-layout=list] .mod-row { grid-template-columns: auto auto minmax(0, 1fr) auto; }
[data-layout=grid] .checkbox { position: absolute; inset: .65rem auto auto .65rem; background-color: var(--appearance-card); }
[data-layout=grid] .artwork { aspect-ratio: 3; }
[data-layout=grid] .artwork svg { width: 2rem; height: 2rem; }
.empty-state {
  display: grid;
  flex: 1;
  align-content: center;
  justify-items: center;
  gap: 0.625rem;
  padding: clamp(1.5rem, 4vw, 2.5rem) var(--group-inset);
  text-align: center;
}

.empty-state__icon {
  inline-size: 2rem;
  block-size: 2rem;
  color: var(--appearance-muted);
}

.empty-state h3,
.empty-state p {
  margin: 0;
}

.empty-state h3 {
  font-size: 1rem;
  font-weight: 600;
}

.empty-state p {
  max-inline-size: 40rem;
  color: var(--appearance-muted);
  font-size: 0.875rem;
  line-height: 1.55;
}

.path-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 15rem), 1fr));
  gap: 0.625rem;
  inline-size: min(100%, 48rem);
  margin-block-start: 0.35rem;
  text-align: start;
}

.path-tile {
  display: grid;
  gap: 0.25rem;
  padding: 0.6875rem 0.8125rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.path-label {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
}

.path-tile code {
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.modal-box {
  background: var(--appearance-card);
  color: var(--text);
}

.modal-title {
  margin: 0 0 0.5rem;
  font-size: 1.0625rem;
  font-weight: 650;
}

.technical {
  font-family: ui-monospace, monospace;
}

</style>
