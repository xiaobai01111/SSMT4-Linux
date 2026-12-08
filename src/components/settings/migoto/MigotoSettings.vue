<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/input.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/toggle.css'
import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import { migotoTargetIssue } from '@/features/games/migoto'
import type { MigotoMode } from '@/features/games/launch'
import type { MigotoChange, MigotoDeployment, MigotoOptions, MigotoSnapshot } from '@/features/mods/migoto'
import AppIcon from '@/components/icons/AppIcon.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import MigotoAdvancedSection from './MigotoAdvancedSection.vue'
import MigotoDirectoriesSection from './MigotoDirectoriesSection.vue'
import MigotoModeSettings from './MigotoModeSettings.vue'
import MigotoPackages from './MigotoPackages.vue'

const t = useUiText()
const id = useId()

const bridge = import.meta.client ? window.ssmt4Desktop?.migoto : undefined
const snapshot = shallowRef<MigotoSnapshot>()
const drafts = ref(new Map<string, MigotoOptions>())
const importerId = ref('')
const requestAction = ref<Update['action'] | 'read'>()
const cleanup = shallowRef<{ key: string, text: string }>()
const cleanupReadFailure = ref('')
const busy = computed(() => requestAction.value !== undefined || !!cleanupReadFailure.value)
const failure = ref('')
const receipt = ref<{ key: string, params?: Record<string, string> }>()

const saveButton = useTemplateRef<HTMLButtonElement>('saveButton')
const bridgeBox = useTemplateRef<HTMLElement>('bridgeBox')
const localFoldersDetails = useTemplateRef<HTMLDetailsElement>('localFoldersDetails')
const modeSettings = useTemplateRef<InstanceType<typeof MigotoModeSettings>>('modeSettings')

type DeploymentTarget = { importer: string, taskId: string, mode: MigotoMode }
type Update = { action: 'save', change: MigotoChange }
  | (DeploymentTarget & ({ action: 'deploy', packages: MigotoDeployment } | { action: 'undeploy' }))

useFeedbackNotice(() => {
  const issue = cleanup.value
  if (!issue) return
  const readError = cleanupReadFailure.value
  return {
    type: 'warning', title: t('settings.navigation.migoto'), persistent: true,
    text: readError ? `${t(issue.text)} ${t(readError)}` : t(issue.text),
    action: readError ? {
      label: t('migoto.cleanup.refresh'), run: refreshCleanupStatus, disabled: () => requestAction.value !== undefined,
    } : undefined,
  }
})

const injectionMethods = ['hook', 'direct'] as const
const maxDelay = 0x7fffffff
const maxTimeout = Math.floor(maxDelay / 1000)

const importer = computed(() => snapshot.value?.enabled ? snapshot.value.importers.find(entry => entry.id === importerId.value) : undefined)
const { status: installStatus, reading: installReading } = useGameInstallStatus(
  () => importer.value?.taskId ? importer.value.gameId : undefined,
)
const deployTargetIssue = computed(() => {
  const taskId = importer.value?.taskId
  if (!taskId) return 'migoto.deployment.noGameInstall'
  if (installReading.value) return 'game.install.reading'
  const { installed, imported } = installStatus.value ?? {}
  if ((installed ?? imported)?.jobId !== taskId) return 'game.launch.migotoUnavailable'
  return migotoTargetIssue(installed, imported, taskId)
})

function deployIssue(mode: MigotoMode) {
  return deployTargetIssue.value ?? (mode !== 'dx11' && installStatus.value?.installed?.entryInPrefix
    ? 'migoto.deployment.directEntryRequired' : undefined)
}

const draft = computed(() => drafts.value.get(importerId.value))
const dx12Library = computed({
  get: () => draft.value?.dx12Library ?? '',
  set: (value: string) => { if (draft.value) draft.value.dx12Library = value || undefined },
})
const assetFolder = computed(() => importer.value?.dx12 ? 'ModDX12' : importer.value?.id === 'wwmi' ? 'Mod' : undefined)
const bridgeConfigured = computed(() => !!importer.value?.options.executable.trim())
const bridgeModified = computed(() => draft.value?.executable !== importer.value?.options.executable)
const localPathsModified = computed(() => {
  const saved = importer.value?.options, current = draft.value
  return Boolean(saved && current && (['packageDirectory', 'libraryDirectory', 'dx12Library'] as const)
    .some(key => (saved[key] ?? '') !== (current[key] ?? '')))
})
const bridgeBadge = computed(() => {
  if (bridgeModified.value) return { label: t('migoto.bridge.statusUnsaved'), tone: 'badge-soft badge-warning' }
  if (bridgeConfigured.value) return { label: t('migoto.bridge.statusReady'), tone: 'badge-soft badge-success' }
  return { label: t('migoto.bridge.statusMissing'), tone: 'badge-soft badge-error' }
})
const isModified = computed(() => !!(draft.value && importer.value && !sameOptions(draft.value, importer.value.options)))

const paths = computed(() => {
  if (!snapshot.value || !importer.value) return
  const base = snapshot.value.dataDir.replace(/\/$/, '')
  const taskId = importer.value.taskId ?? '<taskID>'
  const data = `${base}/3DMigoto/${taskId}`
  const game = `${base}/Game/${taskId}`
  return {
    data, importer: `${data}/Importer`, ini: `${data}/Importer/d3dx.ini`,
    // WWMI 的同一目录由下面的操作区展示，不再另列路径。
    mods: assetFolder.value === 'Mod' ? undefined : `${game}/Mod`, shaderFixes: `${game}/ShaderFixes`,
  }
})

function sameOptions(left: MigotoOptions, right: MigotoOptions) {
  // 文件路径为空时宿主可省略字段；其余设置仍按当前草稿中的字段比较。
  return (left.dx12Library ?? '') === (right.dx12Library ?? '') &&
    (Object.keys(left) as (keyof MigotoOptions)[]).every(key => key === 'dx12Library' || left[key] === right[key])
}

function applySnapshot(reply: MigotoSnapshot, change?: MigotoChange) {
  // 同一游戏的草稿可跨刷新保留；资源把导入器重绑给另一游戏时，不得带走旧草稿。
  drafts.value = new Map(reply.importers.map(entry => {
    const previous = snapshot.value?.importers.find(item => item.id === entry.id && item.gameId === entry.gameId)
    const current = previous && drafts.value.get(entry.id)
    const baseline = change && 'importer' in change && entry.id === change.importer ? change.settings : previous?.options
    return [entry.id, current && baseline && !sameOptions(current, baseline) ? current : { ...entry.options }]
  }))
  snapshot.value = reply
  if (!drafts.value.has(importerId.value)) importerId.value = reply.importers[0]?.id ?? ''
}

async function refreshCleanupStatus() {
  if (!bridge || cleanup.value?.key !== 'migoto.cleanup.partial' || requestAction.value === 'read') return
  requestAction.value = 'read'
  try {
    const reply = await bridge.read()
    if ('error' in reply) throw reply
    applySnapshot(reply)
    cleanupReadFailure.value = ''
  } catch (cause) {
    // 保留原清理诊断，只允许重读状态，不重放清理操作。
    cleanupReadFailure.value = handledFailure('migoto_read', cause, 'migoto.cleanup.statusUnavailable')
  } finally {
    requestAction.value = undefined
  }
}

async function update(request?: Update) {
  if (!bridge || busy.value) return
  requestAction.value = request?.action ?? 'read'
  const change = request?.action === 'save' ? request.change : undefined
  const deployment = request && request.action !== 'save' ? request : undefined
  failure.value = ''
  cleanup.value = undefined
  receipt.value = undefined
  try {
    const reply = deployment?.action === 'deploy'
      ? await bridge.deploy(deployment.importer, deployment.taskId, deployment.mode, deployment.packages)
      : deployment ? await bridge.undeploy(deployment.importer, deployment.taskId, deployment.mode)
        : change ? await bridge.save(change) : await bridge.read()
    if ('error' in reply) throw reply
    const savedImporter = change && 'importer' in change ? reply.importers.find(entry => entry.id === change.importer) : undefined
    if (change && ('enabled' in change ? reply.enabled !== change.enabled : !savedImporter))
      throw new Error('MIGOTO_SAVE_SCOPE_MISMATCH')
    if (deployment) {
      const row = reply.importers.find(entry => entry.id === deployment.importer && entry.taskId === deployment.taskId)
      const mode = deployment.mode
      const present = mode === 'dx11' ? !!row?.deployment : !!row?.dx12Deployments?.includes(mode)
      if (!row || present !== (deployment.action === 'deploy')) throw new Error('MIGOTO_DEPLOYMENT_SCOPE_MISMATCH')
    }

    applySnapshot(reply, change)
    if (deployment) receipt.value = { key: `migoto.deployment.${deployment.action}Done` }
    else if (change) receipt.value = savedImporter
      ? { key: 'migoto.actions.saved', params: { importer: savedImporter.name } }
      : { key: 'migoto.global.saved' }
  } catch (cause) {
    const fallback = deployment ? `migoto.deployment.${deployment.action}Failed` : change ? 'migoto.saveFailed' : 'migoto.readFailed'
    const key = gameErrorKey(cause)
    if (key === 'migoto.cleanup.kept' || key === 'migoto.cleanup.partial') {
      const text = handledFailure('migoto_save', cause, { notice: key, taskId: deployment?.taskId })
      cleanup.value = { key, text }
      if (key === 'migoto.cleanup.partial') await refreshCleanupStatus()
    } else {
      failure.value = handledFailure(request ? 'migoto_save' : 'migoto_read', cause, key ?? fallback)
    }
  } finally {
    requestAction.value = undefined
  }
}

function changeGlobal(event: Event) {
  if (!snapshot.value) return
  const input = event.currentTarget as HTMLInputElement
  const enabled = input.checked
  input.checked = snapshot.value.enabled
  void update({ action: 'save', change: { enabled } })
}

function saveDraft() {
  if (!draft.value || !importer.value || busy.value) return
  draft.value.delay = Math.min(maxDelay, Math.max(0, Math.round(Number(draft.value.delay)) || 0))
  draft.value.timeout = Math.min(maxTimeout, Math.max(1, Math.round(Number(draft.value.timeout)) || 1))
  void update({ action: 'save', change: { importer: importer.value.id, settings: { ...draft.value } } })
}

function resetDraft() {
  if (importer.value) drafts.value.set(importer.value.id, { ...importer.value.options })
}

function deploy(mode: MigotoMode, packages: MigotoDeployment) {
  const selected = importer.value
  if (selected?.taskId && !deployIssue(mode) && bridgeConfigured.value && !bridgeModified.value)
    void update({ action: 'deploy', importer: selected.id, taskId: selected.taskId, mode, packages })
}

function undeploy(mode: MigotoMode) {
  const selected = importer.value
  if (selected?.taskId)
    void update({ action: 'undeploy', importer: selected.id, taskId: selected.taskId, mode })
}

function handleLocate(target: 'bridge' | 'save' | 'local-folders' | 'dx12-library') {
  if (target === 'save') {
    saveButton.value?.scrollIntoView?.({ block: 'center' })
    saveButton.value?.focus()
    return
  }
  if (target === 'bridge') {
    bridgeBox.value?.scrollIntoView?.({ block: 'center' })
    bridgeBox.value?.querySelector<HTMLInputElement>('input')?.focus()
    return
  }
  if (target === 'local-folders' && localFoldersDetails.value) {
    localFoldersDetails.value.open = true
    localFoldersDetails.value.scrollIntoView?.({ block: 'center' })
    return
  }
  if (target === 'dx12-library') {
    modeSettings.value?.focusLibrary()
  }
}

useInitialPageLoad(() => requestAction.value === 'read')
onMounted(() => update())
</script>

<template>
  <SettingsForm class="maintenance-settings migoto-settings" :title="t('settings.navigation.migoto')" :subtitle="bridge ? t('migoto.subtitle') : undefined">
    <div v-if="!bridge" class="scope-card desktop-state" role="status">
      <span class="scope-icon"><AppIcon name="monitor" /></span>
      <p>{{ t('migoto.desktopOnly') }}</p>
    </div>

    <div v-if="failure" class="alert alert-soft alert-error" role="alert">
      <span>{{ t(failure) }}</span>
      <button v-if="!snapshot || failure.startsWith('migoto.readFailed')" type="button" class="btn btn-sm" @click="update()">{{ t('settings.retry') }}</button>
    </div>

    <div v-if="requestAction === 'read' || requestAction === 'save'" class="alert alert-soft alert-info"
      :class="{ 'initial-loading-hint': !snapshot && requestAction === 'read' }" role="status">
      <span class="loading loading-spinner loading-xs" aria-hidden="true" />
      <span>{{ t(requestAction === 'read' ? 'migoto.loading' : 'migoto.saving') }}</span>
    </div>
    <p v-else-if="receipt" class="alert alert-soft alert-success" role="status">{{ t(receipt.key, receipt.params) }}</p>

    <SettingsPageSkeleton v-if="!snapshot && requestAction === 'read'" inline :rows="3" />

    <div v-if="snapshot" class="scope-card">
      <section class="scope-global" :aria-labelledby="`${id}-global`">
        <span class="scope-icon"><AppIcon name="shield" /></span>
        <div class="scope-copy">
          <div class="scope-title">
            <label :id="`${id}-global`" :for="`${id}-enabled`">{{ t('migoto.global.title') }}</label>
            <span class="badge badge-sm" :class="snapshot.enabled ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t(snapshot.enabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}
            </span>
          </div>
          <p :id="`${id}-global-hint`" class="field-hint">
            {{ t('migoto.global.description') }} {{ t('migoto.global.disableImpact') }}
          </p>
        </div>
        <input
          :id="`${id}-enabled`"
          :checked="snapshot.enabled"
          :disabled="busy"
          type="checkbox"
          role="switch"
          class="toggle toggle-sm toggle-primary"
          :aria-describedby="`${id}-global-hint`"
          @change="changeGlobal"
        />
      </section>

      <section v-if="importer" class="scope-game" :aria-labelledby="`${id}-game-heading`">
        <div class="game-picker">
          <label :id="`${id}-game-heading`" :for="`${id}-game`" class="field-label">{{ t('migoto.injection.importer') }}</label>
          <select :id="`${id}-game`" v-model="importerId" class="select select-sm" :disabled="busy && requestAction !== 'read'" @change="update()">
            <option v-for="entry in snapshot.importers" :key="entry.id" :value="entry.id">
              {{ entry.gameName ?? t('migoto.injection.unregisteredGame', { gameId: entry.gameId }) }}
            </option>
          </select>
        </div>
        <div class="card-actions">
          <span v-if="isModified" class="badge badge-sm badge-soft badge-warning">{{ t('game.settings.unsaved') }}</span>
          <button type="button" class="btn btn-sm" :disabled="busy || !isModified" @click="resetDraft">
            <AppIcon name="refresh" />{{ t('migoto.actions.reset') }}
          </button>
          <button ref="saveButton" type="button" class="btn btn-sm btn-primary" :disabled="busy || !isModified" @click="saveDraft">
            {{ t('migoto.actions.save') }}
          </button>
        </div>
      </section>
    </div>

    <div v-if="snapshot?.enabled && !snapshot.importers.length" class="alert alert-soft alert-info" role="status">
      <span>{{ t('migoto.registryMissing') }}</span>
      <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'resource-check' } }">{{ t('resource.missing.openSettings') }}</NuxtLink>
    </div>

    <MigotoModeSettings
      v-if="snapshot && importer && draft"
      ref="modeSettings"
      :key="`${importer.id}:${importer.gameId}:${importer.gameName ?? ''}:${importer.taskId ?? ''}`"
      v-model:library="dx12Library"
      :importer="importer"
      :bridge-configured="bridgeConfigured"
      :bridge-unsaved="bridgeModified"
      :package-unsaved="draft.packageDirectory !== importer.options.packageDirectory"
      :draft-modified="isModified"
      :disabled="busy"
      @locate="handleLocate"
    >
      <template #configuration="{ mode }">
        <div v-if="mode === 'dx11'" class="injection-row">
          <span class="field-caption">{{ t('migoto.injection.method') }}</span>
          <div class="segmented-group" role="radiogroup" :aria-label="t('migoto.injection.method')">
            <label
              v-for="option in injectionMethods"
              :key="option"
              class="segmented-option"
              :class="{ 'segmented-option--active': draft.injection === option }"
            >
              <input v-model="draft.injection" type="radio" :name="`${id}-injection`" :value="option" class="sr-radio" />
              <span>{{ t(`migoto.injection.${option}`) }}</span>
            </label>
          </div>
        </div>
      </template>

      <template #environment="{ mode }">
        <section ref="bridgeBox" class="workspace-section environment-section" :aria-labelledby="`${id}-bridge-heading`">
          <header class="section-head">
            <div class="section-head__title">
              <AppIcon name="cpu" class="section-icon" />
              <h3 :id="`${id}-bridge-heading`" class="section-title">{{ t('migoto.bridge.title') }}</h3>
            </div>
            <span class="badge badge-sm" :class="bridgeBadge.tone">{{ bridgeBadge.label }}</span>
          </header>

          <div class="bridge-primary-grid">
            <div class="field-item">
              <GamePathInput v-model="draft.executable" :label="t('migoto.bridge.executable')" />
              <p class="field-hint">{{ t('migoto.bridge.executableHint') }}</p>
              <p v-if="importer.dx12 && (mode === 'dx12' || mode === 'zzmidx12')" class="field-hint">{{ t('migoto.bridge.projectBunnyHint') }}</p>
            </div>
            <div class="field-item">
              <label class="field-label" :for="`${id}-bridge-args`">{{ t('migoto.bridge.arguments') }}</label>
              <input :id="`${id}-bridge-args`" v-model="draft.arguments" class="input input-sm technical" type="text" dir="ltr" />
            </div>
          </div>

          <details
            v-if="mode === 'dx11' || (mode === 'wwmi-dx12' && importer.wwmiDx12)"
            ref="localFoldersDetails"
            class="collapse collapse-arrow disclosure local-folders"
          >
            <summary class="collapse-title local-folders__summary">
              <span class="local-folders__title"><AppIcon name="folder" class="section-icon" />{{ t('migoto.paths.localFolders') }}</span>
              <span v-if="localPathsModified" class="badge badge-xs badge-soft badge-warning">{{ t('game.settings.unsaved') }}</span>
              <span v-else-if="draft.packageDirectory.trim() || (mode === 'dx11' && draft.libraryDirectory.trim())" class="badge badge-xs badge-soft badge-info">
                {{ t('migoto.download.localFolderReady') }}
              </span>
            </summary>
            <div class="collapse-content local-folders__content">
              <div class="paths-grid">
                <div class="field-item">
                  <GamePathInput v-model="draft.packageDirectory" :label="t('migoto.paths.packageDirectory')" kind="directory" :described-by="`${id}-package-hint`" />
                  <p :id="`${id}-package-hint`" class="field-hint">{{ t('migoto.paths.packageDirectoryHint') }}</p>
                </div>
                <div v-if="mode === 'dx11'" class="field-item">
                  <GamePathInput v-model="draft.libraryDirectory" :label="t('migoto.paths.libraryDirectory')" kind="directory" :described-by="`${id}-library-hint`" />
                  <p :id="`${id}-library-hint`" class="field-hint">{{ t('migoto.paths.libraryDirectoryHint') }}</p>
                </div>
              </div>
              <p class="field-hint">{{ t('migoto.paths.installHint') }}</p>
            </div>
          </details>
        </section>

        <MigotoPackages
          v-if="bridge"
          :mode="mode"
          :bridge="bridge"
          :importer="importer"
          :request-action="requestAction"
          :bridge-configured="bridgeConfigured"
          :bridge-modified="bridgeModified"
          :local-paths-modified="localPathsModified"
          :deploy-target-issue="deployIssue(mode)"
          allow-locate
          @deploy="deploy"
          @undeploy="undeploy"
          @locate="handleLocate"
        />
      </template>

      <template #directories="{ mode }">
        <MigotoDirectoriesSection
          :mode="mode"
          :bridge="bridge"
          :data-dir="snapshot.dataDir"
          :importer="importer"
          :paths="paths"
          :asset-folder="assetFolder"
          :disabled="busy"
        />
      </template>

      <template #advanced="{ mode }">
        <MigotoAdvancedSection v-if="mode === 'dx11'" :draft="draft" />
      </template>
    </MigotoModeSettings>
  </SettingsForm>
</template>

<style scoped>
.migoto-settings {
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
  --site-accent: var(--appearance-accent);
  gap: 0.875rem;
}

/* 覆盖 main.css 的 unlayered button/select 样式，确保 daisyUI 按钮文字与字号一致。 */
.migoto-settings :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.migoto-settings :deep(a.btn) {
  text-decoration: none;
}

.migoto-settings :deep(:disabled) {
  color: var(--appearance-muted);
}

.migoto-settings :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.migoto-settings :deep(.select),
.migoto-settings :deep(.input) {
  color: var(--text);
  border-color: var(--appearance-border);
  background: var(--appearance-card);
}

.migoto-settings :deep(.select),
.migoto-settings :deep(.input),
.migoto-settings :deep(.btn),
.migoto-settings :deep(p),
.migoto-settings :deep(label) {
  font-size: 0.875rem;
}

.migoto-settings :deep(.btn-xs) {
  font-size: 0.75rem;
}

.migoto-settings :deep(.btn svg) {
  inline-size: 0.9rem;
  block-size: 0.9rem;
  flex-shrink: 0;
}

.migoto-settings :deep(.editor-field) {
  display: grid;
  gap: 0.3rem;
  min-inline-size: 0;
}

.migoto-settings :deep(.editor-field > label) {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
}

.migoto-settings :deep(.field-hint) {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.78125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.migoto-settings :deep(.field-caption) {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
}

.scope-card {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
  overflow: hidden;
}

.desktop-state {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  padding: 0.9375rem var(--group-inset);
}

.desktop-state p {
  margin: 0;
  color: var(--appearance-muted);
}

.scope-global,
.scope-game {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1rem;
  min-inline-size: 0;
  padding: 0.875rem var(--group-inset);
}

.scope-game {
  flex-wrap: wrap;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-200);
}

.scope-icon {
  display: grid;
  place-items: center;
  inline-size: 2.125rem;
  block-size: 2.125rem;
  flex-shrink: 0;
  border: 1px solid var(--appearance-border);
  border-radius: 0.6rem;
  background: var(--color-base-200);
  color: var(--appearance-accent);
}

.scope-icon svg {
  inline-size: 1.1rem;
  block-size: 1.1rem;
}

.scope-copy {
  display: grid;
  flex: 1 1 16rem;
  gap: 0.2rem;
  min-inline-size: 0;
}

.scope-title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.scope-title label {
  font-size: 0.9375rem;
  font-weight: 650;
  cursor: pointer;
}

.game-picker {
  display: flex;
  flex: 1 1 16rem;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem 0.75rem;
  min-inline-size: 0;
}

.game-picker .field-label {
  flex-shrink: 0;
  font-size: 0.8125rem;
  font-weight: 600;
}

.game-picker .select {
  flex: 1 1 12rem;
  max-inline-size: 24rem;
  min-inline-size: 0;
}

.card-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.workspace-section {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.75rem;
  min-inline-size: 0;
  padding: 0.9375rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
}

.section-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  min-inline-size: 0;
}

.section-head__title {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  min-inline-size: 0;
}

.section-icon {
  inline-size: 1rem;
  block-size: 1rem;
  flex-shrink: 0;
  color: var(--appearance-muted);
}

.section-title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
  line-height: 1.35;
}

.injection-row {
  display: grid;
  gap: 0.45rem;
  min-inline-size: 0;
}

.segmented-group {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.3rem;
  padding: 0.2rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
}

.segmented-option {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  min-block-size: 2rem;
  padding: 0.25rem 0.625rem;
  border: 1px solid transparent;
  border-radius: calc(var(--radius-field) - 2px);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 600;
  text-align: center;
  cursor: pointer;
  transition: background-color 140ms ease, border-color 140ms ease, color 140ms ease;
}

.segmented-option:hover {
  color: var(--text);
}

.segmented-option--active {
  border-color: color-mix(in srgb, var(--appearance-accent) 42%, var(--appearance-border));
  background: color-mix(in srgb, var(--appearance-accent) 12%, var(--appearance-card));
  color: var(--text);
}

.segmented-option:has(:focus-visible) {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}

.sr-radio {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}

.bridge-primary-grid,
.paths-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.75rem 1rem;
  min-inline-size: 0;
}

.field-item {
  display: grid;
  gap: 0.3rem;
  align-content: start;
  min-inline-size: 0;
}

.field-label {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
}

.local-folders {
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.local-folders__summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  min-block-size: 2.5rem;
  padding: 0.45rem 2.25rem 0.45rem 0.75rem;
  font-size: 0.8125rem;
  font-weight: 600;
  cursor: pointer;
}

.local-folders__title {
  display: flex;
  align-items: center;
  gap: 0.45rem;
}

.local-folders__content {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.65rem;
  padding: 0.75rem;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  border-end-start-radius: calc(var(--radius-field) - 1px);
  border-end-end-radius: calc(var(--radius-field) - 1px);
}

.technical {
  font-family: ui-monospace, monospace;
}

.badge {
  white-space: nowrap;
}

@container (max-width: 40rem) {
  .bridge-primary-grid,
  .paths-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}

@container (max-width: 30rem) {
  .scope-global {
    flex-wrap: wrap;
  }

  .scope-game .card-actions {
    inline-size: 100%;
  }

  .segmented-group {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .segmented-option {
    transition: none;
  }
}
</style>
