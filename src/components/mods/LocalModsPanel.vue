<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/checkbox.css'
import 'daisyui/components/input.css'
import 'daisyui/components/list.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { ModAction, ModOperation } from '@/features/mods/migoto'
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

const props = defineProps<{
  available: boolean
  selectedEntry?: GameModSummary
  mods: LocalModEntry[]
  modsDirectory: string
  disabledModsDirectory: string
  shaderFixesDirectory: string
  preferences: ModPreferences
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
const statusFilter = ref<LocalModFilter>(props.preferences.defaultFilter)
const selectedIds = ref<string[]>([])
const previewMode = ref(false)
const previewMods = ref<LocalModEntry[]>([])
const dialog = useTemplateRef<HTMLDialogElement>('confirm')
const confirmation = shallowRef<{
  action: 'disable' | 'uninstall'
  entries: Pick<LocalModEntry, 'id' | 'name' | 'relativePath'>[]
}>()

const filterOptions = ['all', 'enabled', 'disabled'] as const
const effectiveMods = computed(() => props.blocked ? [] : props.mods.length ? props.mods : previewMode.value ? previewMods.value : [])
const filteredMods = computed(() => filterLocalMods(effectiveMods.value, {
  query: query.value,
  filter: statusFilter.value,
  sort: props.preferences.localSort,
}))
const selectedSet = computed(() => new Set(selectedIds.value))
const actionableById = computed(() => new Map(effectiveMods.value
  .filter(entry => entry.actionable !== false).map(entry => [entry.id, entry])))
const selectable = computed(() => filteredMods.value.filter(entry => entry.actionable !== false))
const allFilteredSelected = computed(() => selectable.value.length > 0
  && selectable.value.every(entry => selectedSet.value.has(entry.id)))
const hasLocalBridge = computed(() => props.available && Boolean(props.selectedEntry?.importer?.taskId))
const canOperate = computed(() => !props.busy && !props.blocked && (hasLocalBridge.value || previewMode.value))
const showNoticeStrip = computed(() => previewMode.value || !props.available || !props.selectedEntry?.importer?.taskId)
const canOpenFolder = computed(() => !props.busy && hasLocalBridge.value)
const canConfirm = computed(() => canOperate.value && (confirmation.value?.entries.every(target => {
  const current = actionableById.value.get(target.id)
  return current?.name === target.name && current.relativePath === target.relativePath
}) ?? false))

watch(() => props.preferences.defaultFilter, next => {
  statusFilter.value = next
})

// 安装任务变化也要清空草稿，不能把旧安装的选择带到同一游戏的新目录。
watch([() => props.selectedEntry?.game.id, () => props.selectedEntry?.importer?.taskId], () => {
  selectedIds.value = []
  query.value = ''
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
  previewMods.value = createPreviewLocalMods(props.selectedEntry)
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
  <section class="local-mods" :aria-labelledby="`${id}-title`">
    <header class="panel-head">
      <div class="panel-title">
        <h2 :id="`${id}-title`">{{ t('mods.local.title') }}</h2>
        <span v-if="!blocked" class="badge badge-xs badge-ghost tabular-nums">{{ t('mods.local.listCount', { count: filteredMods.length }) }}</span>
      </div>
      <div class="panel-actions">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="!canOpenFolder"
          :title="folderTooltip()"
          @click="openEntryFolder()"
        >
          <AppIcon name="folder" />
          {{ t('mods.local.openModsFolder') }}
        </button>
        <button type="button" class="btn btn-sm" :disabled="busy || !hasLocalBridge" @click="emit('refresh')">
          <AppIcon name="refresh" />
          {{ t('mods.actions.refresh') }}
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="busy || !hasLocalBridge"
          @click="emit('change', { kind: 'import', enabled: preferences.autoEnableOnImport })"
        >
          <AppIcon name="plus" />
          {{ t('mods.local.importMod') }}
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="busy || !hasLocalBridge"
          @click="emit('change', { kind: 'import-archive' })"
        >
          <AppIcon name="box" />
          {{ t('mods.local.importArchive') }}
        </button>
      </div>
    </header>

    <div class="toolbar">
      <label class="input input-sm toolbar-search">
        <AppIcon name="search" />
        <input
          v-model="query"
          type="search"
          :aria-label="t('mods.local.searchPlaceholder')"
          :placeholder="t('mods.local.searchPlaceholder')"
        />
      </label>

      <div class="segmented-group" role="group" :aria-label="t('mods.local.filterLabel')">
        <button
          v-for="option in filterOptions"
          :key="option"
          type="button"
          class="segmented-option"
          :class="{ 'segmented-option--active': statusFilter === option }"
          :aria-pressed="statusFilter === option"
          @click="statusFilter = option"
        >
          {{ t(`mods.local.filter.${option}`) }}
        </button>
      </div>

      <div class="batch-actions">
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
        <div v-else-if="!selectedEntry.importer" role="status" class="alert alert-soft alert-warning">
          <span>{{ t('mods.local.noImporter', { game: selectedEntry.displayName }) }}</span>
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: '3dmigoto' } }">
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

    <div class="list-header mod-grid">
      <label class="list-select-all">
        <input
          type="checkbox"
          class="checkbox checkbox-sm"
          :checked="allFilteredSelected"
          :disabled="!selectable.length"
          :aria-label="t('mods.local.selectAll')"
          @change="toggleAllVisible"
        />
      </label>
      <span class="list-header__name">{{ t('mods.local.columns.name') }}</span>
      <span class="list-header__status">{{ t('mods.local.columns.status') }}</span>
      <span class="list-header__actions">{{ t('mods.local.columns.actions') }}</span>
    </div>

    <ul v-if="filteredMods.length" class="list mod-list">
        <li v-for="entry in filteredMods" :key="entry.id" class="list-row mod-grid mod-row">
          <input
            type="checkbox"
            class="checkbox checkbox-sm"
            :checked="selectedSet.has(entry.id)"
            :disabled="entry.actionable === false"
            :aria-label="entry.name"
            @change="toggleSelection(entry.id)"
          />
          <span class="mod-row__icon" :class="{ 'mod-row__icon--active': entry.enabled }" aria-hidden="true">
            <AppIcon name="folder" />
          </span>
          <div class="list-col-grow mod-row__body">
            <div class="mod-row__title">
              <strong class="mod-name">{{ entry.name }}</strong>
              <span v-if="entry.category" class="badge badge-xs badge-ghost">
                {{ resolveModCategoryLabel(entry.category, t) }}
              </span>
              <span v-if="entry.version" class="badge badge-xs badge-ghost technical">{{ entry.version }}</span>
              <span v-if="entry.actionable === false" class="badge badge-xs badge-soft badge-warning">
                {{ t('mods.local.looseIni') }}
              </span>
            </div>
            <div v-if="preferences.showModDetails" class="mod-row__meta">
              <code class="mod-path technical" dir="ltr">{{ entry.relativePath }}</code>
              <span v-if="entry.author">{{ entry.author }}</span>
              <span v-if="entry.size">{{ formatBytes(entry.size) }}</span>
              <span v-if="entry.updatedAt">{{ entry.updatedAt }}</span>
            </div>
          </div>
          <div class="mod-row__status">
            <span class="badge badge-xs" :class="entry.enabled ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t(entry.enabled ? 'mods.local.statusEnabled' : 'mods.local.statusDisabled') }}
            </span>
          </div>
          <div class="row-actions">
            <button
              type="button"
              class="btn btn-xs btn-ghost"
              :disabled="!canOperate || entry.actionable === false || entry.enabled"
              @click="change('enable', [entry.id])"
            >
              {{ t('mods.local.actionEnable') }}
            </button>
            <button
              type="button"
              class="btn btn-xs btn-ghost"
              :disabled="!canOperate || entry.actionable === false || !entry.enabled"
              @click="change('disable', [entry.id])"
            >
              {{ t('mods.local.actionDisable') }}
            </button>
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
          </div>
        </li>
      </ul>

    <div v-else class="empty-state">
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

<style scoped>
/* 面板、工具条与列表共用同一套列宽变量：表头和每一行严格对齐，
   不再出现表头两列、行内五列的错位。 */
.local-mods {
  --mod-cols: auto 1.5rem minmax(0, 1fr) 5.5rem 21rem;
  display: flex;
  flex: 1;
  flex-direction: column;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

.panel-head,
.panel-title,
.panel-actions,
.toolbar,
.batch-actions,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.panel-head {
  justify-content: space-between;
  padding: 0.875rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

.panel-title {
  gap: 0.625rem;
}

.panel-title h2 {
  margin: 0;
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  font-weight: 650;
  line-height: 1.4;
}

.toolbar {
  padding: 0.625rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
  background: var(--color-base-200);
}

.toolbar-search {
  flex: 1 1 14rem;
  min-inline-size: 0;
  background: var(--appearance-card);
}

.toolbar-search input {
  min-inline-size: 0;
}

.toolbar-search svg,
.panel-actions svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.segmented-group {
  display: inline-grid;
  grid-auto-flow: column;
  gap: 0.25rem;
  padding: 0.1875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
}

.segmented-option {
  padding: 0.25rem 0.6875rem;
  border: 0;
  border-radius: calc(var(--radius-field) - 0.125rem);
  background: transparent;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 550;
}

.segmented-option:hover {
  background: var(--hover);
  color: var(--text);
}

.segmented-option--active {
  background: var(--color-primary);
  color: var(--color-primary-content);
  font-weight: 600;
}

.batch-actions {
  margin-inline-start: auto;
}

.notice-strip {
  display: grid;
  gap: 0.5rem;
}

.notice-strip:not(:empty) {
  padding: 0.75rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

/* 表头与行复用同一组网格列，保证名称、状态、操作三列纵向对齐。 */
.mod-grid {
  display: grid;
  grid-template-columns: var(--mod-cols);
  align-items: center;
  gap: 0.75rem;
  padding: 0.625rem var(--group-inset);
}

.list-header {
  border-block-end: 1px solid var(--appearance-border);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
}

/* 表头与行使用同一组固定列宽：全选框跨过复选框与图标两列，名称、状态、操作依次对齐。 */
.list-select-all {
  display: inline-flex;
  grid-column: 1 / 3;
  align-items: center;
  cursor: pointer;
}

.list-header__actions {
  text-align: end;
}

.mod-list {
  margin: 0;
  padding: 0;
}

.mod-row {
  border-block-end: 1px solid color-mix(in srgb, var(--appearance-border) 60%, transparent);
}

.mod-row:last-child {
  border-block-end: 0;
}

.mod-row:hover {
  background: var(--hover);
}

.mod-row__icon {
  display: grid;
  place-items: center;
  inline-size: 1.5rem;
  block-size: 1.5rem;
  color: var(--appearance-muted);
}

.mod-row__icon--active {
  color: var(--color-success);
}

.mod-row__icon svg {
  inline-size: 1.125rem;
  block-size: 1.125rem;
}

.mod-row__body {
  display: grid;
  gap: 0.25rem;
  min-inline-size: 0;
}

.mod-row__title,
.mod-row__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem 0.625rem;
  min-inline-size: 0;
}

.mod-name {
  font-size: 0.9375rem;
  font-weight: 600;
}

.mod-row__meta {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.mod-path {
  overflow-wrap: anywhere;
}

.mod-row__status {
  display: flex;
  justify-content: flex-start;
}

.row-actions {
  flex-wrap: nowrap;
  justify-content: flex-end;
  gap: 0.125rem;
}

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

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

/* 窄宽度下收起状态列并让操作换到第二行，避免四个按钮把名称挤成竖排。 */
@container (max-width: 60rem) {
  .local-mods {
    --mod-cols: auto 1.5rem minmax(0, 1fr) 21rem;
  }

  .list-header__status,
  .mod-row__status {
    display: none;
  }
}

@container (max-width: 44rem) {
  .batch-actions {
    margin-inline-start: 0;
  }

  .local-mods {
    --mod-cols: auto 1.5rem minmax(0, 1fr);
  }

  .list-header__actions {
    display: none;
  }

  .row-actions {
    grid-column: 1 / -1;
    justify-content: flex-start;
  }
}
</style>
