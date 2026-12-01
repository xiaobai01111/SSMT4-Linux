<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/input.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/status.css'
import 'daisyui/components/toggle.css'
import 'daisyui/utilities/join.css'
import { handledFailure } from '@/diagnostics/operations'
import { migotoTargetIssue } from '@/features/games/migoto'
import type { MigotoChange, MigotoDeployment, MigotoOptions, MigotoSnapshot } from '@/features/mods/migoto'
import AppIcon from '@/components/icons/AppIcon.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import MigotoPackages from './MigotoPackages.vue'

const t = useUiText()
const id = useId()

const bridge = import.meta.client ? window.ssmt4Desktop?.migoto : undefined
const snapshot = shallowRef<MigotoSnapshot>()
const drafts = ref(new Map<string, MigotoOptions>())
const importerId = ref('')
const requestAction = ref<Update['action'] | 'read'>()
const busy = computed(() => requestAction.value !== undefined)
const failure = ref('')
const receipt = ref<{ key: string, params?: Record<string, string> }>()

type Update = { action: 'save', change: MigotoChange }
  | { action: 'deploy', importer: string, packages: MigotoDeployment }
  | { action: 'undeploy', importer: string }

const injectionMethods = ['hook', 'direct'] as const
const methods = ['direct', 'shell'] as const
const priorities = ['idle', 'belowNormal', 'normal', 'aboveNormal', 'high'] as const
const advancedKeys = ['forceRendering', 'silentWarnings', 'hunting', 'exportShaders', 'callLogging', 'debugLogging'] as const
const advancedTotal = advancedKeys.length
const maxDelay = 0x7fffffff
const maxTimeout = Math.floor(maxDelay / 1000)

const importer = computed(() => snapshot.value?.importers.find(entry => entry.id === importerId.value))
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
const draft = computed(() => drafts.value.get(importerId.value))
const bridgeConfigured = computed(() => !!importer.value?.options.executable.trim())
const bridgeModified = computed(() => draft.value?.executable !== importer.value?.options.executable)
const enabledAdvancedCount = computed(() => advancedKeys.filter(key => draft.value?.[key]).length)
const timeoutDisplay = computed(() => timeoutSeconds(Number(draft.value?.timeout)))
const delayDisplay = computed(() => Math.min(maxDelay, Math.max(0, Math.round(Number(draft.value?.delay)) || 0)))
const isModified = computed(() => !!(draft.value && importer.value && !sameOptions(draft.value, importer.value.options)))

const directoryInputs = computed(() => {
  const options = draft.value
  if (!options) return []
  return [
    { hint: 'package', field: 'packageDirectory', options },
    { hint: 'library', field: 'libraryDirectory', options },
  ] as const
})

const paths = computed(() => {
  if (!snapshot.value || !importer.value) return
  const base = snapshot.value.dataDir.replace(/\/$/, '')
  const taskId = importer.value.taskId ?? '<taskID>'
  const data = `${base}/3DMigoto/${taskId}`
  const game = `${base}/Game/${taskId}`
  return { data, importer: `${data}/Importer`, ini: `${data}/Importer/d3dx.ini`, mods: `${game}/Mod`, shaderFixes: `${game}/ShaderFixes` }
})

function sameOptions(left: MigotoOptions, right: MigotoOptions) {
  return (Object.keys(left) as (keyof MigotoOptions)[]).every(key => left[key] === right[key])
}

async function update(request?: Update) {
  if (!bridge || busy.value) return
  requestAction.value = request?.action ?? 'read'
  const change = request?.action === 'save' ? request.change : undefined
  const deployment = request && request.action !== 'save' ? request : undefined
  failure.value = ''
  receipt.value = undefined
  try {
    const reply = deployment?.action === 'deploy'
      ? await bridge.deploy(deployment.importer, deployment.packages)
      : deployment ? await bridge.undeploy(deployment.importer)
        : change ? await bridge.save(change) : await bridge.read()
    if ('error' in reply) throw reply
    const savedImporter = change && 'importer' in change ? reply.importers.find(entry => entry.id === change.importer) : undefined
    if (change && ('enabled' in change ? reply.enabled !== change.enabled : !savedImporter))
      throw new Error('MIGOTO_SAVE_SCOPE_MISMATCH')

    // 其他导入器的未保存草稿（以及保存期间的新编辑）不随宿主快照一起覆盖。
    drafts.value = new Map(reply.importers.map(entry => {
      const current = drafts.value.get(entry.id)
      const baseline = change && 'importer' in change && entry.id === change.importer
        ? change.settings
        : snapshot.value?.importers.find(previous => previous.id === entry.id)?.options
      return [entry.id, current && baseline && !sameOptions(current, baseline) ? current : { ...entry.options }]
    }))
    snapshot.value = reply
    if (!drafts.value.has(importerId.value)) importerId.value = reply.importers[0]?.id ?? ''
    if (deployment) receipt.value = { key: `migoto.deployment.${deployment.action}Done` }
    else if (change) receipt.value = savedImporter
      ? { key: 'migoto.actions.saved', params: { importer: savedImporter.name } }
      : { key: 'migoto.global.saved' }
  } catch (cause) {
    const key = deployment ? `migoto.deployment.${deployment.action}Failed` : change ? 'migoto.saveFailed' : 'migoto.readFailed'
    failure.value = handledFailure(request ? 'migoto_save' : 'migoto_read', cause, key)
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
  draft.value.delay = delayDisplay.value
  draft.value.timeout = timeoutDisplay.value
  void update({ action: 'save', change: { importer: importer.value.id, settings: { ...draft.value } } })
}

function timeoutSeconds(value: number) {
  return Math.min(maxTimeout, Math.max(1, Math.round(value) || 1))
}

function setTimeoutSeconds(value: number) {
  if (draft.value) draft.value.timeout = timeoutSeconds(value)
}

function resetDraft() {
  if (importer.value) drafts.value.set(importer.value.id, { ...importer.value.options })
}

function deploy(packages: MigotoDeployment) {
  const selected = importer.value
  if (selected && !deployTargetIssue.value && bridgeConfigured.value && !bridgeModified.value)
    void update({ action: 'deploy', importer: selected.id, packages })
}

function undeploy() {
  const selected = importer.value
  if (selected?.taskId && selected.deployment)
    void update({ action: 'undeploy', importer: selected.id })
}

onMounted(() => update())
</script>

<template>
  <SettingsForm class="maintenance-settings migoto-settings" :title="t('settings.navigation.migoto')" :subtitle="bridge ? t('migoto.subtitle') : undefined">
    <template v-if="importer && draft" #action>
      <div class="header-actions">
        <button type="button" class="btn btn-sm" :disabled="busy || !isModified" @click="resetDraft">
          <AppIcon name="refresh" />{{ t('migoto.actions.reset') }}
        </button>
        <button type="button" class="btn btn-sm btn-primary" :disabled="busy || !isModified" @click="saveDraft">
          <span v-if="requestAction === 'save'" class="loading loading-spinner loading-xs" aria-hidden="true" />
          {{ t('migoto.actions.save') }}
        </button>
      </div>
    </template>

    <p v-if="!bridge" class="alert alert-soft alert-info" role="status">{{ t('migoto.desktopOnly') }}</p>
    <div v-if="failure" class="alert alert-soft alert-error" role="alert">
      <span>{{ t(failure) }}</span>
      <button v-if="!snapshot || failure.startsWith('migoto.readFailed')" type="button" class="btn btn-sm" @click="update()">{{ t('settings.retry') }}</button>
    </div>
    <div v-if="requestAction === 'read' || requestAction === 'save'" class="alert alert-soft alert-info" role="status">
      <span class="loading loading-spinner loading-xs" aria-hidden="true" />
      <span>{{ t(requestAction === 'read' ? 'migoto.loading' : 'migoto.saving') }}</span>
    </div>
    <p v-else-if="receipt" class="alert alert-soft alert-success" role="status">{{ t(receipt.key, receipt.params) }}</p>

    <section v-if="snapshot" class="card card-border section-card global-card" :class="{ 'global-card--active': snapshot.enabled }" :aria-labelledby="`${id}-global`">
      <div class="card-body">
        <div class="global-card__row">
          <span class="overview-icon" :class="{ 'overview-icon--success': snapshot.enabled }" aria-hidden="true">
            <AppIcon name="shield" />
          </span>
          <div class="global-card__text">
            <div class="global-card__head">
              <label :id="`${id}-global`" :for="`${id}-enabled`" class="global-card__title">{{ t('migoto.global.title') }}</label>
              <span class="badge badge-sm" :class="snapshot.enabled ? 'badge-soft badge-success' : 'badge-ghost'">
                {{ t(snapshot.enabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}
              </span>
            </div>
            <p :id="`${id}-global-hint`" class="field-hint">{{ t('migoto.global.description') }}</p>
          </div>
          <input :id="`${id}-enabled`" :checked="snapshot.enabled" :disabled="busy" type="checkbox" role="switch"
            class="toggle toggle-sm toggle-primary global-card__switch" :aria-describedby="`${id}-global-hint`" @change="changeGlobal" />
        </div>
      </div>
    </section>

    <div v-if="snapshot && !snapshot.importers.length" class="alert alert-soft alert-info" role="status">
      <span>{{ t('migoto.registryMissing') }}</span>
      <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'resource-check' } }">{{ t('resource.missing.openSettings') }}</NuxtLink>
    </div>

    <section v-if="snapshot && importer && draft" class="overview-stats" :aria-label="t('settings.navigation.migoto')">
      <div class="overview-stat">
        <span class="overview-icon" aria-hidden="true"><AppIcon name="layers" /></span>
        <div class="overview-meta">
          <span class="overview-label">{{ t('migoto.overview.importer') }}</span>
          <strong class="overview-value">
            <span class="badge badge-sm badge-soft badge-info">{{ importer.name }}</span>
            <span>{{ t(`migoto.injection.${draft.injection}`) }}</span>
          </strong>
          <span class="overview-sub technical"><bdi>{{ importer.gameId }}</bdi></span>
        </div>
      </div>

      <div class="overview-stat">
        <span class="overview-icon" aria-hidden="true"><AppIcon name="box" /></span>
        <div class="overview-meta">
          <span class="overview-label">{{ t('migoto.overview.bridgeAndPaths') }}</span>
          <strong class="overview-value">
            {{ t(`migoto.bridge.method.${draft.method}`) }} · {{ t(`migoto.bridge.priority.${draft.priority}`) }}
          </strong>
          <span class="overview-sub tabular-nums">
            {{ t('migoto.bridge.delayValue', { n: delayDisplay }) }}
          </span>
        </div>
      </div>

      <div class="overview-stat">
        <span class="overview-icon" :class="{ 'overview-icon--success': snapshot.enabled }" aria-hidden="true"><AppIcon name="shield" /></span>
        <div class="overview-meta">
          <span class="overview-label">{{ t('migoto.global.title') }}</span>
          <strong class="overview-value">
            <span class="status status-sm" :class="snapshot.enabled ? 'status-success' : 'status-neutral'" aria-hidden="true" />
            {{ t(snapshot.enabled ? 'migoto.global.enabled' : 'migoto.global.disabled') }}
          </strong>
          <span class="overview-sub tabular-nums">
            {{ t('migoto.overview.activeOptions', { active: enabledAdvancedCount, total: advancedTotal, timeout: timeoutDisplay }) }}
          </span>
        </div>
      </div>
    </section>

    <section v-if="snapshot && importer && draft" class="card card-border section-card" :aria-labelledby="`${id}-injection-heading`">
      <div class="card-body">
        <header class="section-head">
          <h3 :id="`${id}-injection-heading`" class="section-title">{{ t('migoto.injection.title') }}</h3>
          <span class="badge badge-sm badge-soft badge-info technical"><bdi>{{ importer.repo }}</bdi></span>
        </header>

        <div class="injection-split">
          <div class="field-tile">
            <label :for="`${id}-importer`" class="field-label">{{ t('migoto.injection.importer') }}</label>
            <select :id="`${id}-importer`" v-model="importerId" class="select select-sm"
              :disabled="busy && requestAction !== 'read'" @change="update()">
              <option v-for="entry in snapshot.importers" :key="entry.id" :value="entry.id">
                {{ entry.gameName ?? t('migoto.injection.unregisteredGame', { gameId: entry.gameId }) }}
              </option>
            </select>
          </div>

          <div class="field-tile">
            <span class="field-caption">{{ t('migoto.injection.method') }}</span>
            <div class="segmented-group" role="radiogroup" :aria-label="t('migoto.injection.method')">
              <label v-for="option in injectionMethods" :key="option" class="segmented-option"
                :class="{ 'segmented-option--active': draft.injection === option }">
                <input v-model="draft.injection" type="radio" :name="`${id}-injection`" :value="option" class="sr-radio" />
                <span>{{ t(`migoto.injection.${option}`) }}</span>
              </label>
            </div>
          </div>
        </div>

        <div class="paths-grid">
          <div v-for="{ field, hint, options } in directoryInputs" :key="field" class="field-tile">
            <GamePathInput :key="importerId" v-model="options[field]" :label="t(`migoto.paths.${field}`)"
              kind="directory" :described-by="`${id}-${hint}-hint`" />
            <p :id="`${id}-${hint}-hint`" class="field-hint">{{ t(`migoto.paths.${field}Hint`) }}</p>
          </div>
        </div>
        <p class="install-note">{{ t('migoto.paths.installHint') }}</p>
      </div>
    </section>

    <section v-if="paths" class="card card-border section-card" :aria-labelledby="`${id}-paths-heading`">
      <div class="card-body">
        <header class="section-head">
          <h3 :id="`${id}-paths-heading`" class="section-title">{{ t('migoto.paths.title') }}</h3>
          <span v-if="importer?.taskId" class="badge badge-sm badge-soft badge-info technical">#{{ importer.taskId }}</span>
        </header>

        <dl class="paths-grid">
          <div v-for="(path, key) in paths" :key="key" class="field-tile" :class="{ 'field-tile--wide': key === 'data' }">
            <dt class="field-caption">{{ t(`migoto.paths.${key}`) }}</dt>
            <dd class="technical managed-path" dir="ltr">{{ path }}</dd>
          </div>
        </dl>
      </div>
    </section>

    <section v-if="draft && importer" class="card card-border section-card" :aria-labelledby="`${id}-bridge-heading`">
      <div class="card-body">
        <header class="section-head">
          <h3 :id="`${id}-bridge-heading`" class="section-title">{{ t('migoto.bridge.title') }}</h3>
          <span class="badge badge-sm badge-ghost tabular-nums">
            {{ t(`migoto.bridge.method.${draft.method}`) }} · {{ t('migoto.bridge.delayValue', { n: delayDisplay }) }}
          </span>
        </header>

        <div class="bridge-primary-grid">
          <div class="field-tile">
            <GamePathInput :key="importer.id" v-model="draft.executable" :label="t('migoto.bridge.executable')" />
            <p class="field-hint">{{ t('migoto.bridge.executableHint') }}</p>
          </div>

          <div class="field-tile">
            <label class="field-label" :for="`${id}-bridge-args`">{{ t('migoto.bridge.arguments') }}</label>
            <input :id="`${id}-bridge-args`" v-model="draft.arguments" class="input input-sm technical" type="text" dir="ltr" />
          </div>
        </div>

        <div class="bridge-runtime-grid">
          <div class="field-tile">
            <label class="field-label" :for="`${id}-bridge-method`">{{ t('migoto.bridge.method') }}</label>
            <select :id="`${id}-bridge-method`" v-model="draft.method" class="select select-sm">
              <option v-for="method in methods" :key="method" :value="method">{{ t(`migoto.bridge.method.${method}`) }}</option>
            </select>
          </div>

          <div class="field-tile">
            <label class="field-label" :for="`${id}-bridge-priority`">{{ t('migoto.bridge.priority') }}</label>
            <select :id="`${id}-bridge-priority`" v-model="draft.priority" class="select select-sm">
              <option v-for="priority in priorities" :key="priority" :value="priority">{{ t(`migoto.bridge.priority.${priority}`) }}</option>
            </select>
          </div>

          <div class="field-tile bridge-delay-tile">
            <div class="field-tile__head">
              <label class="field-label" :for="`${id}-bridge-delay`">{{ t('migoto.bridge.delay') }}</label>
              <span class="badge badge-xs badge-ghost tabular-nums">{{ t('migoto.bridge.delayValue', { n: delayDisplay }) }}</span>
            </div>
            <input :id="`${id}-bridge-delay`" v-model.number="draft.delay" class="input input-sm tabular-nums" type="number" min="0" :max="maxDelay"
              @change="draft.delay = delayDisplay" />
          </div>
        </div>
      </div>
    </section>

    <section v-if="draft" class="card card-border section-card" :aria-labelledby="`${id}-advanced-heading`">
      <div class="card-body">
        <header class="section-head">
          <h3 :id="`${id}-advanced-heading`" class="section-title">{{ t('migoto.advanced.title') }}</h3>
          <span class="badge badge-sm tabular-nums" :class="enabledAdvancedCount ? 'badge-soft badge-info' : 'badge-ghost'">
            {{ t('migoto.advanced.enabledCount', { count: enabledAdvancedCount, total: advancedTotal }) }}
          </span>
        </header>

        <div class="switch-grid">
          <div v-for="key in advancedKeys" :key="key" class="switch-tile" :class="{ 'switch-tile--active': draft[key] }">
            <div class="switch-tile__head">
              <label :for="`${id}-${key}`">{{ t(`migoto.advanced.${key}`) }}</label>
              <input :id="`${id}-${key}`" v-model="draft[key]" type="checkbox" role="switch"
                class="toggle toggle-sm toggle-primary" :aria-describedby="`${id}-${key}-hint`" />
            </div>
            <p :id="`${id}-${key}-hint`">{{ t(`migoto.advanced.${key}Hint`) }}</p>
          </div>
        </div>

        <div class="timeout-tile">
          <div class="timeout-tile__info">
            <div class="timeout-tile__title">
              <label :for="`${id}-timeout`">{{ t('migoto.advanced.timeout') }}</label>
              <span class="badge badge-xs badge-ghost tabular-nums">{{ t('migoto.advanced.secondsValue', { n: timeoutDisplay }) }}</span>
            </div>
            <p :id="`${id}-timeout-hint`">{{ t('migoto.advanced.timeoutHint') }}</p>
          </div>
          <div class="join timeout-join">
            <button type="button" class="btn btn-sm btn-square join-item" :aria-label="t('migoto.advanced.timeoutDecrease')"
              :disabled="timeoutDisplay <= 1" @click="setTimeoutSeconds(timeoutDisplay - 1)">−</button>
            <input :id="`${id}-timeout`" v-model.number="draft.timeout" class="input input-sm join-item tabular-nums" type="number" min="1" :max="maxTimeout"
              :aria-describedby="`${id}-timeout-hint`" @change="setTimeoutSeconds(Number(draft.timeout))" />
            <button type="button" class="btn btn-sm btn-square join-item" :aria-label="t('migoto.advanced.timeoutIncrease')"
              :disabled="timeoutDisplay >= maxTimeout" @click="setTimeoutSeconds(timeoutDisplay + 1)">+</button>
          </div>
        </div>
      </div>
    </section>

    <MigotoPackages v-if="bridge && importer" :bridge="bridge" :importer="importer"
      :request-action="requestAction" :bridge-configured="bridgeConfigured" :bridge-modified="bridgeModified"
      :deploy-target-issue="deployTargetIssue"
      @deploy="deploy" @undeploy="undeploy" />
  </SettingsForm>
</template>

<style scoped>
.migoto-settings {
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
  --site-accent: var(--appearance-accent);
}

/* 覆盖 main.css 的 unlayered button/select 样式，确保 daisyUI 按钮文字与字号一致。 */
.migoto-settings :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.migoto-settings :deep(:disabled) {
  color: var(--appearance-muted);
  cursor: default;
}

.migoto-settings :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.migoto-settings :deep(:is(.btn, .select)) {
  font-size: 0.875rem;
}

.migoto-settings svg {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

.header-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}

.global-card {
  transition: border-color 0.15s, background-color 0.15s;
}

.global-card--active {
  border-color: color-mix(in srgb, var(--color-success) 45%, var(--appearance-border));
}

.global-card__row {
  display: flex;
  align-items: center;
  gap: 0.875rem;
}

.global-card__text {
  display: grid;
  gap: 0.25rem;
  flex: 1;
  min-inline-size: 0;
}

.global-card__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.global-card__title {
  font-size: 1rem;
  font-weight: 650;
  cursor: pointer;
}

.global-card__switch {
  flex: none;
}

.overview-icon--success {
  background: color-mix(in srgb, var(--color-success) 16%, transparent);
  color: var(--color-success);
}

.overview-stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.75rem;
}

.overview-stat {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  min-inline-size: 0;
  padding: 0.9375rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.overview-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  border-radius: 0.625rem;
  background: color-mix(in srgb, var(--appearance-accent) 15%, transparent);
  color: var(--appearance-accent);
}

.overview-icon svg {
  inline-size: 1.25rem;
  block-size: 1.25rem;
}

.overview-meta {
  display: grid;
  gap: 0.125rem;
  min-inline-size: 0;
}

.overview-label {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.overview-value {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4375rem;
  font-size: 1rem;
  font-weight: 650;
  line-height: 1.3;
  overflow-wrap: anywhere;
}

.overview-sub {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.section-card {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
}

.section-card > :deep(.card-body) {
  display: grid;
  gap: 0.875rem;
  padding: 1.125rem var(--group-inset);
}

.section-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

.section-title {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}

.section-title::before {
  content: '';
  inline-size: 0.22rem;
  block-size: 1.05em;
  border-radius: 1rem;
  background: var(--appearance-accent);
}

.field-caption,
.field-label,
.field-tile :deep(.editor-field > label) {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
  line-height: 1.4;
}

.segmented-option:has(:focus-visible) {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}

.sr-radio {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  margin: 0;
  opacity: 0;
  pointer-events: none;
}

.injection-split,
.bridge-primary-grid,
.paths-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.75rem;
}

.bridge-runtime-grid,
.switch-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.75rem;
}

.field-tile,
.switch-tile {
  display: grid;
  align-content: start;
  gap: 0.4375rem;
  min-inline-size: 0;
  padding: 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.field-tile--wide {
  grid-column: 1 / -1;
}

.field-hint {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.managed-path {
  margin: 0;
  color: var(--text);
  font-size: 0.8125rem;
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.install-note {
  padding: 0.625rem 0.875rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.field-tile__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem;
}

.field-tile .badge-ghost,
.timeout-tile .badge-ghost {
  border-color: var(--appearance-border);
  background: var(--color-base-100);
  color: var(--appearance-muted);
}

.section-head .badge-ghost {
  color: var(--appearance-muted);
}

.field-tile :deep(.editor-field) {
  display: grid;
  gap: 0.4375rem;
  min-inline-size: 0;
}

.field-tile :is(.input, .select),
.field-tile :deep(.input) {
  inline-size: 100%;
  min-inline-size: 0;
  background: var(--color-base-100);
}

.field-tile :deep(.path-controls .btn:enabled) {
  background: var(--color-base-100);
}

.segmented-group {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.375rem;
  padding: 0.25rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
}

.segmented-option {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  min-block-size: 2.25rem;
  padding: 0.375rem 0.75rem;
  border-radius: calc(var(--radius-field) - 0.125rem);
  color: var(--appearance-muted);
  font-size: 0.875rem;
  font-weight: 500;
  text-align: center;
  cursor: pointer;
  transition: background-color 0.15s, color 0.15s;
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

.segmented-option--active:hover {
  background: var(--color-primary);
  color: var(--color-primary-content);
}

.switch-tile {
  transition: border-color 0.15s, background-color 0.15s;
}

.switch-tile--active {
  border-color: color-mix(in srgb, var(--appearance-accent) 45%, var(--appearance-border));
  background: color-mix(in srgb, var(--appearance-accent) 6%, var(--color-base-200));
}

.switch-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}

.switch-tile__head label,
.timeout-tile__title label {
  font-size: 0.9375rem;
  font-weight: 600;
  cursor: pointer;
}

.switch-tile p,
.timeout-tile p {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.timeout-tile {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1rem;
  padding: 0.875rem 1rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.timeout-tile__info {
  display: grid;
  gap: 0.25rem;
  min-inline-size: 0;
  flex: 1;
}

.timeout-tile__title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4375rem;
}

/* 使用一组可聚焦的步进按钮，避免同时显示浏览器自带和卡片上的两套箭头。 */
.timeout-join {
  flex: none;
}

.timeout-join .btn:enabled {
  background: var(--color-base-100);
}

@container (max-width: 38rem) {
  .global-card__row {
    flex-wrap: wrap;
  }
}

.timeout-join input {
  inline-size: 3.75rem;
  padding-inline: 0.25rem;
  background: var(--color-base-100);
  text-align: center;
  appearance: textfield;
}

.timeout-join input::-webkit-inner-spin-button {
  appearance: none;
}

.technical {
  font-family: ui-monospace, monospace;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.badge {
  white-space: nowrap;
}

@container (max-width: 52rem) {
  .switch-grid,
  .bridge-runtime-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .bridge-delay-tile {
    grid-column: 1 / -1;
  }
}

@container (max-width: 38rem) {
  .injection-split,
  .paths-grid,
  .bridge-primary-grid,
  .overview-stats {
    grid-template-columns: minmax(0, 1fr);
  }
}

@container (max-width: 30rem) {
  .bridge-runtime-grid,
  .switch-grid,
  .segmented-group {
    grid-template-columns: minmax(0, 1fr);
  }

  .timeout-tile {
    flex-wrap: wrap;
  }
}

@media (prefers-reduced-motion: reduce) {
  .global-card,
  .segmented-option,
  .switch-tile {
    transition: none;
  }
}
</style>
