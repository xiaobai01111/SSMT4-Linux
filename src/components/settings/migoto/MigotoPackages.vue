<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/status.css'
import 'daisyui/components/table.css'
import { handledFailure } from '@/diagnostics/operations'
import type { MigotoBridge, MigotoDeployment, MigotoSnapshot, MigotoVersion } from '@/features/mods/migoto'
import { formatBytes } from '@/features/downloads/jobs'
import { protonReleaseDate as releaseDate } from '@/features/runtime/proton'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{
  bridge: MigotoBridge
  importer: MigotoSnapshot['importers'][number]
  requestAction?: 'read' | 'save' | 'deploy' | 'undeploy'
  bridgeConfigured: boolean
  bridgeModified: boolean
  deployTargetIssue?: string
}>()
const emit = defineEmits<{ deploy: [packages: MigotoDeployment], undeploy: [] }>()
const t = useUiText()
const jobs = useVersionJobsStore()
const id = useId()
const core = 'xxmi-libs'
const kinds = ['local', 'releases'] as const
type Kind = typeof kinds[number]
type List = { rows?: MigotoVersion[], error?: string }
const states = shallowReactive(new Map<string, Record<Kind, List>>())
const tasks = computed(() => {
  const rows = new Map<string, string>()
  for (const job of jobs.active) if (job.kind === 'migoto') rows.set(job.releaseId, job.jobId)
  return rows
})
const showingImporter = ref(false)
const source = computed({
  get: () => showingImporter.value ? props.importer.id : core,
  set: (value: string) => { showingImporter.value = value !== core },
})
const active = computed(() => states.get(source.value))
const loadingLocal = computed(() => !active.value?.local.rows && !active.value?.local.error)
const downloaded = computed(() => new Set(active.value?.local.rows?.map(item => item.version)))
const taskId = (version: string) => tasks.value.get(`${source.value}:${version}`)
const selections = ref<MigotoDeployment>({ library: '', importer: '' })
const importerLabel = computed(() => t('migoto.download.package', { importer: props.importer.name }))
const sourceOptions = computed(() => [
  { id: core, label: t('migoto.download.libraries') },
  { id: props.importer.id, label: importerLabel.value },
])
const choices = computed(() => [
  { key: 'library' as const, name: t('migoto.download.libraries'), rows: states.get(core)?.local.rows },
  { key: 'importer' as const, name: importerLabel.value, rows: states.get(props.importer.id)?.local.rows },
])
const deployable = computed(() => !props.requestAction && props.importer.taskId && !props.deployTargetIssue
  && props.bridgeConfigured && !props.bridgeModified
  && choices.value.every(({ key, rows }) => rows?.some(item => item.version === selections.value[key])))
const deployStatusDot = computed(() => {
  if (props.requestAction === 'deploy' || props.requestAction === 'undeploy') return 'status-info'
  if (props.importer.deployment) return 'status-success'
  return props.importer.taskId ? 'status-warning' : 'status-neutral'
})
const deploymentStatus = computed(() => {
  if (props.requestAction === 'deploy') return t('migoto.deployment.deploying')
  if (props.requestAction === 'undeploy') return t('migoto.deployment.undeploying')
  const { taskId, deployment, name } = props.importer
  if (!taskId) return t('migoto.deployment.noGameInstall')
  if (!deployment) return t('migoto.deployment.notDeployed', { task: taskId })
  if (!deployment.library || !deployment.importer) return t('migoto.deployment.legacy', { task: taskId })
  return t('migoto.deployment.deployed', { task: taskId, library: deployment.library, importer: name, version: deployment.importer })
})

function stateFor(key: string) {
  const existing = states.get(key)
  if (existing) return existing
  const state = shallowReactive<Record<Kind, List>>({ local: {}, releases: {} })
  states.set(key, state)
  return state
}

async function load(key: string, kind: Kind) {
  const state = stateFor(key)
  // 切换来源后按来源存放列表；同来源的旧读取也不能覆盖刷新或下载后的结果。
  const pending: List = {}
  state[kind] = pending
  try {
    const reply = await props.bridge[kind](key)
    if (state[kind] !== pending) return
    if ('error' in reply) throw reply
    state[kind] = { rows: reply }
  } catch (cause) {
    if (state[kind] === pending)
      state[kind] = { error: handledFailure('migoto_read', cause, `migoto.download.${kind}Failed`) }
  }
}

async function download(row: MigotoVersion) {
  const key = source.value
  if (row.downloadable === false || downloaded.value.has(row.version)) return
  const before = stateFor(key).local
  const job = await jobs.enqueueMigoto(key, row.version)
  // 已发布版本可能返回已结算的任务号；如果完成计数未触发重读，在这里刷新。
  if (job && job.phase === 'complete' && states.get(key)?.local === before) void load(key, 'local')
}

watch([() => props.importer.id, source], ([selected, current], previous) => {
  if (selected !== previous?.[0]) {
    selections.value = { library: '', importer: '' }
    void load(core, 'local')
    void load(selected, 'local')
  } else {
    void load(current, 'local')
  }
  void load(current, 'releases')
}, { immediate: true })
watch(() => jobs.completed.migoto, () => {
  void load(core, 'local')
  void load(props.importer.id, 'local')
})
onScopeDispose(() => states.clear())
</script>

<template>
  <section class="card card-border section-card migoto-packages" :aria-labelledby="`${id}-title`">
    <div class="card-body">
      <header class="section-head">
        <h3 :id="`${id}-title`" class="section-title">{{ t('migoto.download.title') }}</h3>
        <span class="badge badge-sm badge-soft badge-info technical"><bdi>{{ importer.repo }}</bdi></span>
      </header>

      <div class="source-tile">
        <span class="field-caption">{{ t('migoto.download.source') }}</span>
        <div class="segmented-group" role="radiogroup" :aria-label="t('migoto.download.source')">
          <label v-for="option in sourceOptions" :key="option.id" class="segmented-option"
            :class="{ 'segmented-option--active': source === option.id }">
            <input v-model="source" type="radio" :name="`${id}-source`" :value="option.id" class="sr-radio" />
            <span>{{ option.label }}</span>
          </label>
        </div>
      </div>

      <div class="package-panels">
        <section v-for="kind in kinds" :key="kind" class="package-panel" :aria-labelledby="`${id}-${kind}`">
          <div class="package-panel__head">
            <h4 :id="`${id}-${kind}`" class="package-panel__title">{{ t(`migoto.download.${kind}`) }}</h4>
            <span v-if="active?.[kind].rows" class="badge badge-xs badge-ghost tabular-nums">
              {{ active[kind].rows!.length }}
            </span>
          </div>

          <div v-if="active?.[kind].error" class="alert alert-soft alert-error package-alert" role="alert">
            <span>{{ t(active[kind].error!) }}</span>
            <button class="btn btn-sm" type="button" @click="load(source, kind)">{{ t('settings.retry') }}</button>
          </div>
          <div v-else-if="!active?.[kind].rows" class="package-empty" role="status">
            <span class="loading loading-spinner loading-sm" aria-hidden="true" />
            <span>{{ t('migoto.download.loading') }}</span>
          </div>
          <p v-else-if="!active[kind].rows?.length" class="package-empty" role="status">{{ t(`migoto.download.${kind}Empty`) }}</p>
          <div v-else class="table-scroll" tabindex="0" role="region" :aria-labelledby="`${id}-${kind}`">
            <table class="table table-sm table-pin-rows">
              <thead>
                <tr>
                  <th scope="col">{{ t('migoto.download.version') }}</th>
                  <th scope="col">{{ t('migoto.download.size') }}</th>
                  <th scope="col">{{ t('migoto.download.date') }}</th>
                  <th v-if="kind === 'releases'" scope="col" class="action-col">
                    <span class="sr-only">{{ t('migoto.download.action') }}</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="row in active[kind].rows" :key="row.version">
                  <th scope="row" class="version-cell"><bdi>{{ row.version }}</bdi></th>
                  <td class="meta-cell">{{ formatBytes(row.size) }}</td>
                  <td class="meta-cell">
                    <time v-if="row.publishedAt" :datetime="row.publishedAt">{{ releaseDate(row.publishedAt) || '—' }}</time>
                    <template v-else>—</template>
                  </td>
                  <td v-if="kind === 'releases'" class="action-cell">
                    <span v-if="downloaded.has(row.version)" class="badge badge-sm badge-soft badge-success">
                      {{ t('migoto.download.downloaded') }}
                    </span>
                    <span v-else-if="row.downloadable === false" class="badge badge-sm badge-ghost">
                      {{ t('migoto.download.unavailable') }}
                    </span>
                    <NuxtLink v-else-if="taskId(row.version)" class="btn btn-xs"
                      :to="{ name: 'downloads', query: { job: taskId(row.version) } }">
                      {{ t('migoto.download.viewTask') }}
                    </NuxtLink>
                    <button v-else type="button" class="btn btn-xs" @click="download(row)"
                      :disabled="loadingLocal || jobs.isSubmitted('migoto', `${source}:${row.version}`)">
                      {{ t('migoto.download.action') }}
                    </button>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
      </div>

      <section class="deploy-panel" :aria-labelledby="`${id}-deploy`">
        <header class="deploy-panel__head">
          <h4 :id="`${id}-deploy`" class="package-panel__title">{{ t('migoto.deployment.title') }}</h4>
          <span v-if="importer.taskId" class="badge badge-xs badge-ghost technical">#{{ importer.taskId }}</span>
        </header>

        <div class="deploy-status" role="status">
          <span class="status status-sm" :class="deployStatusDot" aria-hidden="true" />
          <span class="deploy-status__text">{{ deploymentStatus }}</span>
        </div>

        <template v-if="importer.taskId">
          <p v-if="deployTargetIssue" class="alert alert-soft alert-warning">{{ t(deployTargetIssue) }}</p>
          <p v-if="bridgeModified || !bridgeConfigured" class="alert alert-soft alert-warning">
            {{ t(bridgeModified ? 'migoto.deployment.bridgeUnsaved' : 'migoto.deployment.bridgeMissing') }}
          </p>

          <div class="deploy-choices">
            <div v-for="{ key, name, rows } in choices" :key="key" class="deploy-field">
              <label :for="`${id}-${key}`" class="field-caption">{{ name }}</label>
              <select :id="`${id}-${key}`" v-model="selections[key]" class="select select-sm" :disabled="!!requestAction || !rows?.length">
                <option value="" disabled>{{ t('migoto.deployment.chooseVersion') }}</option>
                <option v-for="row in rows" :key="row.version" :value="row.version">{{ row.version }}</option>
              </select>
            </div>
          </div>

          <div class="deploy-actions">
            <button class="btn btn-sm btn-primary" type="button" :disabled="!deployable" @click="emit('deploy', { ...selections })">
              <span v-if="requestAction === 'deploy'" class="loading loading-spinner loading-xs" aria-hidden="true" />
              {{ t('migoto.deployment.deploy') }}
            </button>
            <button v-if="importer.deployment" class="btn btn-sm btn-soft btn-error" type="button" :disabled="!!requestAction" @click="emit('undeploy')">
              <span v-if="requestAction === 'undeploy'" class="loading loading-spinner loading-xs" aria-hidden="true" />
              {{ t('migoto.deployment.undeploy') }}
            </button>
          </div>
        </template>
      </section>
    </div>
  </section>
</template>

<style scoped>
.migoto-packages :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.migoto-packages :deep(.btn-error.btn-soft:enabled) {
  color: var(--color-error);
  border-color: color-mix(in srgb, var(--color-error) 28%, var(--appearance-border));
}

.migoto-packages :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.section-card {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
}

.section-card > .card-body {
  display: grid;
  gap: 0.875rem;
  padding: 1.125rem var(--group-inset);
}

.section-head,
.deploy-panel__head,
.package-panel__head {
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

.field-caption {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
  line-height: 1.4;
}

.source-tile,
.deploy-panel {
  display: grid;
  gap: 0.5rem;
  min-inline-size: 0;
  padding: 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.deploy-panel {
  gap: 0.875rem;
  padding: 1rem;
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

.segmented-option:has(:focus-visible) {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}

.sr-radio,
.sr-only {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  margin: 0;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
  opacity: 0;
  pointer-events: none;
}

.package-panels {
  display: grid;
  gap: 0.75rem;
  min-inline-size: 0;
}

.package-panel {
  display: grid;
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.package-panel__head {
  padding: 0.625rem 0.875rem;
}

.package-panel__title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 600;
}

.package-panel__head .badge-ghost,
.deploy-panel__head .badge-ghost {
  border-color: var(--appearance-border);
  background: var(--color-base-100);
  color: var(--appearance-muted);
}

.package-alert {
  margin: 0 0.875rem 0.875rem;
}

.package-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.5rem;
  padding: 1.5rem 1rem;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-100);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  text-align: center;
}

.table-scroll {
  max-block-size: 18rem;
  overflow: auto;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-100);
  scrollbar-width: thin;
}

.table {
  inline-size: 100%;
}

.table :where(th, td) {
  padding-inline: 0.875rem;
  text-align: start;
}

.table thead tr {
  background: var(--color-base-200);
}

.table thead th {
  color: var(--appearance-muted);
  white-space: nowrap;
}

.table tbody tr:hover {
  background: var(--hover);
}

.version-cell {
  font-family: ui-monospace, monospace;
  font-weight: 600;
  overflow-wrap: anywhere;
}

.meta-cell {
  color: var(--appearance-muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.action-col,
.action-cell {
  text-align: end;
  white-space: nowrap;
}

.action-cell .btn:enabled {
  background: var(--color-base-200);
}

.deploy-status {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  padding: 0.625rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
  font-size: 0.875rem;
  line-height: 1.5;
}

.deploy-status .status {
  flex: none;
}

.deploy-status__text {
  min-inline-size: 0;
  overflow-wrap: anywhere;
}

.deploy-choices {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.75rem;
}

.deploy-field {
  display: grid;
  gap: 0.375rem;
  min-inline-size: 0;
}

.deploy-field .select {
  inline-size: 100%;
  min-inline-size: 0;
  background: var(--color-base-100);
}

.deploy-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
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

@container (max-width: 38rem) {
  .deploy-choices {
    grid-template-columns: minmax(0, 1fr);
  }
}

@container (max-width: 30rem) {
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
