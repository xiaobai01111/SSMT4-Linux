<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/status.css'
import 'daisyui/components/table.css'
import MigotoDialog from './MigotoDialog.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import type { DownloadJob } from '@/desktop/bridge'
import type { MigotoBridge, MigotoDependency, MigotoDeployment, MigotoSnapshot, MigotoVersion } from '@/features/mods/migoto'
import { formatBytes, jobPhaseKey } from '@/features/downloads/jobs'
import { loaderFor, loaderIds, loaderPolicy, type MigotoMode } from '@/features/games/launch'
import { migotoCapability, migotoDeployed } from '@/features/games/migoto'
import { protonReleaseDate as releaseDate } from '@/features/runtime/proton'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

type LocateTarget = 'bridge' | 'save' | 'local-folders' | 'dx12-library'

const props = defineProps<{
  bridge: MigotoBridge
  importer: MigotoSnapshot['importers'][number]
  mode: MigotoMode
  requestAction?: 'read' | 'save' | 'deploy' | 'undeploy'
  bridgeConfigured: boolean
  bridgeModified: boolean
  localPathsModified?: boolean
  deployTargetIssue?: string
  allowLocate?: boolean
  locked?: boolean
  gameDirectory?: string
}>()
const emit = defineEmits<{
  deploy: [mode: MigotoMode, packages: MigotoDeployment]
  undeploy: [mode: MigotoMode]
  install: []
  locate: [target: LocateTarget]
}>()

const t = useUiText()
const jobs = useVersionJobsStore()
const id = useId()
const kinds = ['local', 'releases'] as const
type Kind = typeof kinds[number]
type List = { rows?: MigotoVersion[], error?: string }

const states = shallowReactive(new Map<string, Record<Kind, List>>())
const panelOpen = reactive<Record<Kind, boolean>>({ local: false, releases: false })
const versionDialog = useTemplateRef<InstanceType<typeof MigotoDialog>>('versionDialog')
const deploymentDialog = useTemplateRef<InstanceType<typeof MigotoDialog>>('deploymentDialog')

const tasks = computed(() => {
  const rows = new Map<string, DownloadJob>()
  for (const job of jobs.active) if (job.kind === 'migoto' && 'releaseId' in job) rows.set(job.releaseId, job)
  return rows
})

const capability = computed(() => migotoCapability(props.mode, props.importer))
const dependencies = computed(() => capability.value?.dependencies ?? [])
const presentation = (role: string) => loaderPolicy.roles[role] ?? {}
const dx11 = computed(() => loaderFor(props.mode).protocol === 'importer')
const modeAvailable = computed(() => !!capability.value)
const game = computed(() => `${props.importer.gameId}:${props.importer.id}`)
const selection = shallowRef<{ game: string, id: string }>()

// 名称和手动来源来自依赖声明。来源仍由后端核对，界面只展示凭据与操作。
function resourceName({ role, source }: MigotoDependency) {
  const { label, labelFrom, literal } = presentation(role)
  if (literal) return literal
  if (labelFrom === 'source') {
    const id = loaderIds.find(item => loaderFor(item).source === source)
    if (id) return loaderFor(id).tool
  }
  const name = labelFrom === 'loader' ? loaderFor(props.mode).tool : props.importer.name
  return label ? t(label, { importer: name }) : name
}

function localPath(role: string) {
  const option = presentation(role).option
  return option ? props.importer.options[option]?.trim() : undefined
}

const sourceOptions = computed(() => dependencies.value.flatMap(dependency => dependency.source
  ? [{ id: dependency.source, label: resourceName(dependency), dependency }] : []))

const sourceOption = computed(() => {
  const options = sourceOptions.value
  const selected = selection.value
  return (selected?.game === game.value ? options.find(option => option.id === selected.id) : undefined) ?? options[0]
})
const source = computed(() => sourceOption.value?.id)
const selected = computed(() => sourceOption.value?.dependency)
const selectedInfo = computed(() => selected.value ? presentation(selected.value.role) : {})
const releaseHint = computed(() => selectedInfo.value.releaseHint)
const activePin = computed(() => selected.value?.sha256 ? selected.value : undefined)
const managed = computed(() => selectedInfo.value.pinned || !!activePin.value)
const pinnedVersion = computed(() => selected.value?.version)
const active = computed(() => source.value ? states.get(source.value) : undefined)
const downloaded = computed(() => new Map(active.value?.local.rows?.map(item => [item.version, item])))
const taskFor = (version: string) => tasks.value.get(`${source.value}:${version}`)
const showTaskDetails = computed(() => Boolean(activePin.value && dependencies.value.some(item => item.source && presentation(item.role).activity)))

function latestFailure(matches: (releaseId: string) => boolean) {
  // 账本按任务号倒序；新尝试取消后，不应重新冒出更早的失败。
  const latest = jobs.history.find(job => job.kind === 'migoto' && 'releaseId' in job && matches(job.releaseId))
  if (latest?.phase === 'failed') return latest
}

const failedTask = computed(() => showTaskDetails.value && latestFailure(id => id === `${source.value}:${pinnedVersion.value}`))
let alive = true
const selections = ref<MigotoDeployment>({ library: '', importer: '' })
const manual = '@local'

const localSources = computed(() => sourceOptions.value.map(option => option.id))
const deployed = computed(() => migotoDeployed(props.mode, props.importer))
const stale = computed(() => props.importer.staleDeployments?.includes(props.mode))

// 可选版本与固定包分开。没有来源的依赖只能使用对应的手动路径。
const choices = computed(() => dependencies.value.flatMap(item => {
  const { role, source } = item
  const key = presentation(role).choice
  if (!source || !key) return []
  return [{ key, source, name: resourceName(item), rows: states.get(source)?.local.rows, local: !!localPath(role) }]
}))

function cached(sourceId: string, pin: MigotoDependency) {
  return states.get(sourceId)?.local.rows?.some(row => row.version === pin.version
    && (pin.size === undefined || (row.size === pin.size && row.sha256 === pin.sha256)))
}

// 已下载与已部署是不同状态；所有固定来源都使用当前模式的同一份收据。
const fixedDownloads = computed(() => dependencies.value.filter(item => presentation(item.role).card))

function fixedStatus(pin: MigotoDependency) {
  const sourceId = pin.source
  if (!sourceId) {
    const role = presentation(pin.role)
    if (role.manualStatus) return role.manualStatus
    if (!localPath(pin.role)) return 'migoto.download.localDllMissing'
    return props.localPathsModified ? 'migoto.deployment.localUnsaved' : 'migoto.download.localDllReady'
  }
  const local = states.get(sourceId)?.local
  if (!local?.rows) return local?.error ?? 'migoto.download.loading'
  if (cached(sourceId, pin)) return 'migoto.download.downloaded'
  if (local.rows.some(row => row.version === pin.version)) return 'migoto.download.componentConflict'
  const release = `${sourceId}:${pin.version}`
  const job = tasks.value.get(release) ?? latestFailure(releaseId => releaseId === release)
  return job ? jobPhaseKey(job) : 'migoto.deployment.notDownloaded'
}

// 状态文字只表达严重程度，不代替文案本身：就绪用成功色，阻塞部署用警告色。
const readyKeys = new Set([
  'migoto.panel.deployed', 'migoto.panel.cached', 'migoto.download.downloaded', 'migoto.download.complete', 'migoto.deployment.inDeployment',
  'migoto.deployment.sourceSelected', 'migoto.download.localVersionsCount', 'migoto.download.localFolderReady',
  'migoto.download.localDllReady',
])
const blockedKeys = new Set([
  'migoto.deployment.notDownloaded', 'migoto.download.componentConflict', 'migoto.deployment.manualReShade',
  'migoto.deployment.localUnsaved', 'migoto.deployment.awaitingSelection', 'migoto.download.localDllMissing',
  'download.progress.failed', 'download.progress.cancelled',
])

function resourceTone(key: string) {
  if (readyKeys.has(key)) return 'ready'
  if (blockedKeys.has(key)) return 'blocked'
  return 'neutral'
}

function choiceReady({ key, rows, local }: (typeof choices.value)[number]) {
  return selections.value[key] === manual ? local && !props.localPathsModified : rows?.some(row => row.version === selections.value[key])
}

const coreStatus = computed(() => {
  // 部署回执只标明模式；重新进入页面时不能用草稿猜测已部署的核心版本。
  if (deployed.value) return 'migoto.deployment.inDeployment'
  const choice = choices.value[0]
  if (choice && choiceReady(choice)) return 'migoto.deployment.sourceSelected'
  if (choice?.local && selections.value.importer === manual) return 'migoto.deployment.localUnsaved'
  const local = choice && states.get(choice.source)?.local
  if (!local?.rows) return local?.error ?? 'migoto.download.loading'
  if (choice?.local || local.rows.length) return 'migoto.deployment.awaitingSelection'
  const matches = (releaseId: string) => releaseId.startsWith(`${choice?.source}:`)
  const job = jobs.active.find(job => job.kind === 'migoto' && 'releaseId' in job && matches(job.releaseId)) ?? latestFailure(matches)
  return job ? jobPhaseKey(job) : 'migoto.deployment.notDownloaded'
})

function variableSourceSummary(sourceId: string, hasLocalDir: boolean) {
  const local = states.get(sourceId)?.local
  if (!local?.rows) return { key: local?.error ?? 'migoto.download.loading', params: undefined }
  if (local.rows.length) return { key: 'migoto.download.localVersionsCount', params: { count: local.rows.length } }
  if (hasLocalDir) return { key: props.localPathsModified ? 'migoto.deployment.localUnsaved' : 'migoto.download.localFolderReady', params: undefined }
  const matches = (releaseId: string) => releaseId.startsWith(`${sourceId}:`)
  const job = jobs.active.find(job => job.kind === 'migoto' && 'releaseId' in job && matches(job.releaseId)) ?? latestFailure(matches)
  return { key: job ? jobPhaseKey(job) : 'migoto.deployment.notDownloaded', params: undefined }
}

type ReadinessRow = {
  id: string
  label: string
  version?: string
  fixed: boolean
  statusKey: string
  statusParams?: Record<string, string | number>
  sourceId?: string
  locate?: LocateTarget
}

const readinessItems = computed<ReadinessRow[]>(() => dependencies.value.map(item => {
  const id = item.source ?? item.role
  const label = resourceName(item)
  const choice = choices.value.find(row => row.key === presentation(item.role).choice)
  if (choice) {
    const summary = variableSourceSummary(choice.source, choice.local)
    // 部署收据优先。只在未部署且缓存唯一时展示缓存版本，不能把缓存当成正在使用的版本。
    const version = deployed.value ? (dx11.value ? props.importer.deployment?.[choice.key] : undefined)
      : choice.rows?.length === 1 ? choice.rows[0]?.version : undefined
    const statusKey = deployed.value && version ? 'migoto.panel.deployed'
      : summary.params?.count === 1 ? 'migoto.panel.cached' : summary.key
    return { id, label, version, fixed: false, statusKey, statusParams: summary.params, sourceId: item.source }
  }
  return { id, label, fixed: true, version: item.version, statusKey: fixedStatus(item), sourceId: item.source,
    locate: !item.source && presentation(item.role).manual === 'file' ? 'dx12-library' : undefined }
}))

const firstMissingSource = computed(() => {
  const missing = readinessItems.value.find(item => item.sourceId && resourceTone(item.statusKey) === 'blocked')
  return missing?.sourceId ?? sourceOptions.value[0]?.id
})

// 部署依据是缓存回执与已保存的路径，显示文案和任务队列都不授予部署资格。
const fixedResourcesReady = computed(() => dependencies.value.every(item => {
  const role = presentation(item.role)
  if (role.choice) return true
  if (item.source) return !!item.version && cached(item.source, item)
  if (role.manual === 'external') return true
  return role.manual === 'file' && !!localPath(item.role) && !props.localPathsModified
}))

const choicesAllReady = computed(() => choices.value.every(choiceReady))
const deployable = computed(() => modeAvailable.value && !deployed.value && !props.locked && !props.requestAction && !!props.importer.taskId && !props.deployTargetIssue
  && props.bridgeConfigured && !props.bridgeModified && fixedResourcesReady.value
  && choicesAllReady.value)

function deploy() {
  if (!deployable.value) return
  const packages = { library: '', importer: '' }
  for (const { key } of choices.value) {
    if (selections.value[key] !== manual) packages[key] = selections.value[key]
  }
  deploymentDialog.value?.close()
  emit('deploy', props.mode, packages)
}

const deployStatusDot = computed(() => {
  if (props.requestAction === 'deploy' || props.requestAction === 'undeploy') return 'status-info'
  if (stale.value) return 'status-warning'
  if (deployed.value) return 'status-success'
  return props.importer.taskId ? 'status-warning' : 'status-neutral'
})

const deploymentStatus = computed(() => {
  if (props.requestAction === 'deploy') return t('migoto.deployment.deploying')
  if (props.requestAction === 'undeploy') return t('migoto.deployment.undeploying')
  const { taskId, deployment, name } = props.importer
  if (!taskId) return t('migoto.deployment.noGameInstall')
  if (!deployed.value) return t('migoto.deployment.notDeployed', { task: taskId })
  if (stale.value) return t('migoto.deployment.stale')
  if (!dx11.value || !deployment) return t('migoto.deployment.modeDeployed', { task: taskId })
  if (!deployment.library || !deployment.importer) return t('migoto.deployment.legacy', { task: taskId })
  return t('migoto.deployment.deployed', { task: taskId, library: deployment.library, importer: name, version: deployment.importer })
})

const missingLegacyDll = computed(() => readinessItems.value.some(item => item.statusKey === 'migoto.download.localDllMissing'))

const unmetChoiceNeedsDownload = computed(() => choices.value.find(choice => !choiceReady(choice) && !choice.rows?.length && !choice.local))

function inspectSource(sourceId: string) {
  selection.value = { game: game.value, id: sourceId }
  panelOpen.releases = true
  deploymentDialog.value?.close()
  versionDialog.value?.open()
}

function locate(target: LocateTarget) {
  deploymentDialog.value?.close()
  emit('locate', target)
}

function onTogglePanel(kind: Kind, event: Event) {
  panelOpen[kind] = (event.currentTarget as HTMLDetailsElement).open
}

function stateFor(key: string) {
  const existing = states.get(key)
  if (existing) return existing
  const state = shallowReactive<Record<Kind, List>>({ local: {}, releases: {} })
  states.set(key, state)
  return state
}

function canRead(key: string, kind: Kind) {
  if (!alive) return false
  return kind === 'local' ? localSources.value.includes(key) : key === source.value
}

async function load(key: string | undefined, kind: Kind) {
  if (!key || !canRead(key, kind)) return
  const state = stateFor(key)
  // 切换来源后按来源存放列表；同来源的旧读取也不能覆盖刷新或下载后的结果。
  const pending: List = {}
  state[kind] = pending
  try {
    const reply = await props.bridge[kind](key)
    if (states.get(key) !== state || state[kind] !== pending || !canRead(key, kind)) return
    if ('error' in reply) throw reply
    state[kind] = { rows: reply }
  } catch (cause) {
    if (states.get(key) === state && state[kind] === pending && canRead(key, kind))
      state[kind] = { error: handledFailure('migoto_read', cause, `migoto.download.${kind}Failed`) }
  }
}

function matchesPin(row: MigotoVersion) {
  const pin = activePin.value
  return (!pinnedVersion.value || row.version === pinnedVersion.value) && (!pin || row.sha256 === pin.sha256 && row.size === pin.size)
}

function canDownload(row: MigotoVersion) {
  return matchesPin(row) && row.downloadable !== false && (!managed.value || !!row.sha256)
}

function matchesReceipt(row: MigotoVersion) {
  const local = downloaded.value.get(row.version)
  // 同一标签重发不能冒领已安装版本的收据，也不能覆盖旧组件。
  return !!local && (!managed.value || !!row.sha256 && row.sha256 === local.sha256 && row.size === local.size)
}

async function download(row: MigotoVersion) {
  const key = source.value
  if (!key || !active.value?.local.rows || !canDownload(row) || downloaded.value.has(row.version)) return
  // 在提交前冻结附属组件，切换来源或游戏不能改变这次明确选择的下载。
  const companion = selectedInfo.value.companion
  const dependency = dependencies.value.find(item => item.role === companion)
  const job = await enqueue(key, row.version)
  if (job && dependency?.source && dependency.version) await enqueue(dependency.source, dependency.version)
}

async function enqueue(key: string, version: string) {
  const before = states.get(key)?.local
  const job = await jobs.enqueueLoaderRelease(key, version)
  // 固定包及附属组件都可能返回已结算的任务；完成计数没有变化时也要查本地收据。
  if (job && job.phase === 'complete' && states.get(key)?.local === before) void load(key, 'local')
  return job
}

function refreshLocal() {
  for (const key of localSources.value) void load(key, 'local')
}

watch([game, () => props.mode, source, () => props.bridge, () => localSources.value.join(':')],
  ([owner, mode, current, bridge, keys], previous) => {
    if (selection.value && (selection.value.game !== owner || selection.value.id !== current)) selection.value = undefined
    if (owner !== previous?.[0] || mode !== previous?.[1]) {
      selections.value = { library: '', importer: '' }
      panelOpen.local = false
      panelOpen.releases = false
    }
    if (owner !== previous?.[0] || mode !== previous?.[1] || bridge !== previous?.[3] || keys !== previous?.[4]) {
      states.clear()
      refreshLocal()
    }
    void load(current, 'releases')
  }, { immediate: true })
watch(() => jobs.completed.migoto, refreshLocal)
onScopeDispose(() => { alive = false; states.clear() })
</script>

<template>
  <section v-if="modeAvailable || deployed" class="migoto-packages" :aria-labelledby="`${id}-title`">
    <h3 :id="`${id}-title`">{{ t('migoto.panel.components') }}</h3>
    <table class="component-table" :aria-labelledby="`${id}-title`">
      <colgroup><col class="name-col" /><col class="version-col" /><col /><col class="action-column" /></colgroup>
      <thead>
        <tr>
          <th scope="col">{{ t('migoto.panel.component') }}</th>
          <th scope="col">{{ t('migoto.panel.version') }}</th>
          <th scope="col">{{ t('migoto.panel.status') }}</th>
          <th scope="col">{{ t('migoto.panel.action') }}</th>
        </tr>
      </thead>
      <tbody class="readiness-list">
        <tr v-for="item in readinessItems" :key="item.id" class="readiness-row">
          <td>
            {{ item.label }}
            <bdi v-if="item.version" class="mobile-version" dir="ltr">{{ item.version }}</bdi>
          </td>
          <td class="version">
            <bdi dir="ltr">{{ item.version || '—' }}</bdi>
            <small v-if="item.fixed && item.version">{{ t('migoto.download.fixedVersionTag') }}</small>
          </td>
          <td :class="{ warning: resourceTone(item.statusKey) === 'blocked' }">
            {{ t(item.statusKey === 'download.progress.failed' ? 'migoto.panel.failed' : item.statusKey, item.statusParams) }}
          </td>
          <td>
            <button v-if="item.sourceId" type="button" class="text-action" @click="inspectSource(item.sourceId)">
              {{ t(resourceTone(item.statusKey) === 'ready' ? 'migoto.panel.manage' : 'migoto.download.manageSource') }}
            </button>
            <button v-else-if="item.locate && allowLocate" type="button" class="text-action" @click="locate(item.locate)">
              {{ t('migoto.panel.choose') }}
            </button>
          </td>
        </tr>
      </tbody>
    </table>

    <MigotoDialog ref="versionDialog" :title="t('migoto.download.importerPackages')">
      <div v-if="source" class="source-browser">
        <bdi class="technical">{{ managed ? `${sourceOption?.label} · ${pinnedVersion}` : releaseHint && pinnedVersion ? t(releaseHint, { version: pinnedVersion }) : importer.repo }}</bdi>
        <div class="source-bar">
          <span class="block-label">{{ t('migoto.download.source') }}</span>
          <div class="segmented-group" role="radiogroup" :aria-label="t('migoto.download.source')">
            <label
              v-for="option in sourceOptions"
              :key="option.id"
              class="segmented-option"
              :class="{ 'segmented-option--active': source === option.id }"
            >
              <input
                type="radio"
                :name="`${id}-source`"
                :value="option.id"
                class="sr-radio"
                :checked="source === option.id"
                @change="selection = { game, id: option.id }"
              />
              <span>{{ option.label }}</span>
            </label>
          </div>
          <p v-if="managed" class="field-hint">
            {{ t('migoto.download.componentFolder') }} <code dir="ltr">3DMigoto/packages/{{ source }}/{{ pinnedVersion }}/</code>
          </p>
        </div>

        <div class="package-panels">
          <details
            v-for="kind in kinds"
            :key="kind"
            class="package-panel"
            :aria-labelledby="`${id}-${kind}`"
            :open="panelOpen[kind]"
            @toggle="onTogglePanel(kind, $event)"
          >
            <summary class="package-panel__head">
              <span class="package-panel__heading">
                <AppIcon name="chevron" class="panel-chevron" />
                <h4 :id="`${id}-${kind}`" class="package-panel__title">{{ t(`migoto.download.${kind}`) }}</h4>
              </span>
              <span class="package-panel__meta">
                <span v-if="active?.[kind].rows" class="badge badge-xs badge-ghost tabular-nums">
                  {{ active[kind].rows!.length }}
                </span>
                <span v-else-if="active?.[kind].error" class="badge badge-xs badge-soft badge-error">
                  {{ t('settings.retry') }}
                </span>
                <span v-else class="badge badge-xs badge-ghost">
                  {{ t('migoto.download.loading') }}
                </span>
              </span>
            </summary>

            <div class="package-panel__body">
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
                      <th v-if="kind === 'releases' || activePin" scope="col" class="action-col">
                        <span class="sr-only">{{ t(kind === 'releases' ? 'migoto.download.action' : 'migoto.download.installationStatus') }}</span>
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
                        <template v-if="matchesPin(row) && matchesReceipt(row)">
                          <span class="badge badge-sm badge-soft badge-success">
                            {{ t('migoto.download.downloaded') }}
                          </span>
                          <p v-if="showTaskDetails && selectedInfo.supplementHint" class="field-hint package-row-hint">{{ t(selectedInfo.supplementHint) }}</p>
                        </template>
                        <span v-else-if="!canDownload(row)" class="badge badge-sm badge-ghost">
                          {{ t('migoto.download.unavailable') }}
                        </span>
                        <span v-else-if="downloaded.has(row.version)" class="badge badge-sm badge-soft badge-warning">
                          {{ t('migoto.download.componentConflict') }}
                        </span>
                        <template v-else-if="taskFor(row.version)">
                          <p v-if="showTaskDetails" class="field-hint package-row-hint">{{ t(jobPhaseKey(taskFor(row.version)!)) }}</p>
                          <NuxtLink class="btn btn-xs" :to="{ name: 'downloads', query: { job: taskFor(row.version)!.jobId } }">
                            {{ t('migoto.download.viewTask') }}
                          </NuxtLink>
                        </template>
                        <template v-else>
                          <template v-if="failedTask">
                            <span class="badge badge-sm badge-soft badge-error">{{ t(jobPhaseKey(failedTask)) }}</span>
                            <p v-if="failedTask.error" class="field-hint package-row-hint" dir="auto">{{ failedTask.error }}</p>
                            <NuxtLink class="btn btn-xs" :to="{ name: 'downloads', query: { job: failedTask.jobId } }">
                              {{ t('migoto.download.viewTask') }}
                            </NuxtLink>
                          </template>
                          <button
                            type="button"
                            class="btn btn-xs"
                            :disabled="!active.local.rows || jobs.isSubmitted('migoto', `${source}:${row.version}`)"
                            @click="download(row)"
                          >
                            {{ t(failedTask ? 'settings.retry' : 'migoto.download.action') }}
                          </button>
                        </template>
                      </td>
                      <td v-else-if="activePin" class="action-cell">
                        <span v-if="matchesPin(row)" class="badge badge-sm badge-soft badge-success">{{ t('migoto.download.downloaded') }}</span>
                        <span v-else-if="row.version === pinnedVersion" class="badge badge-sm badge-soft badge-warning">{{ t('migoto.download.componentConflict') }}</span>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>
          </details>
        </div>
      </div>
    </MigotoDialog>

    <section class="installation" :aria-labelledby="`${id}-deploy`">
      <div class="deployment-summary">
        <h3 :id="`${id}-deploy`">{{ t('migoto.panel.deployment') }}</h3>
        <span role="status" :class="{ deployed: deployed && !stale }">
          {{ t(!importer.taskId ? 'migoto.workspace.uninstalledShort' : stale ? 'migoto.panel.stale'
            : deployed ? 'migoto.panel.deployed' : 'migoto.workspace.notDeployedShort') }}
        </span>
        <button v-if="importer.taskId" class="btn btn-sm" type="button" :disabled="locked || !!requestAction"
          @click="deploymentDialog?.open()">
          {{ t(deployed ? 'migoto.panel.remove' : 'migoto.panel.deploy') }}
        </button>
        <button v-else-if="allowLocate && importer.gameName" class="btn btn-sm" type="button" :disabled="locked" @click="emit('install')">
          {{ t('migoto.panel.install') }}
        </button>
      </div>
      <p v-if="gameDirectory" class="game-path">{{ t('migoto.panel.location') }}<bdi dir="ltr">{{ gameDirectory }}</bdi></p>
      <p v-else-if="deployTargetIssue && importer.taskId" class="game-path">{{ t(deployTargetIssue) }}</p>
    </section>

    <MigotoDialog ref="deploymentDialog" :title="t(deployed ? 'migoto.panel.remove' : 'migoto.deployment.title')">
      <div class="deploy-panel">
        <div class="deploy-status" role="status">
          <span class="status deploy-dot" :class="deployStatusDot" aria-hidden="true" />
          <span class="deploy-status__text">{{ deploymentStatus }}</span>
        </div>

        <p class="semantics-hint">{{ t(deployed ? 'migoto.panel.disableHint' : 'migoto.deployment.semanticsHint') }}</p>

        <p v-if="deployed && !modeAvailable" class="alert alert-soft alert-warning">
          {{ t('migoto.deployment.unavailableNotice') }}
        </p>

        <div
          v-if="importer.taskId && !deployed && (deployTargetIssue || bridgeModified || !bridgeConfigured || localPathsModified || (!fixedDownloads.length && !fixedResourcesReady) || (choices.length && !choicesAllReady))"
          class="prerequisites-box"
        >
          <span class="block-label">{{ t('migoto.deployment.prerequisitesTitle') }}</span>
          <ul class="prerequisites-list">
            <li v-if="deployTargetIssue" class="prerequisite-row">
              <span class="prerequisite-text">{{ t(deployTargetIssue) }}</span>
            </li>
            <li v-if="bridgeModified || !bridgeConfigured" class="prerequisite-row">
              <span class="prerequisite-text">{{ t(bridgeModified ? 'migoto.deployment.bridgeUnsaved' : 'migoto.deployment.bridgeMissing') }}</span>
              <button
                v-if="allowLocate"
                type="button"
                class="btn btn-xs"
                @click="locate(bridgeModified ? 'save' : 'bridge')"
              >
                {{ t(bridgeModified ? 'migoto.deployment.goSaveDraft' : 'migoto.deployment.goBridge') }}
              </button>
            </li>
            <li v-if="localPathsModified" class="prerequisite-row">
              <span class="prerequisite-text">{{ t('migoto.deployment.localUnsaved') }}</span>
              <button v-if="allowLocate" type="button" class="btn btn-xs" @click="locate('save')">
                {{ t('migoto.deployment.goSaveDraft') }}
              </button>
            </li>
            <li v-if="!fixedDownloads.length && !fixedResourcesReady" class="prerequisite-row">
              <span class="prerequisite-text">{{ t('migoto.deployment.resourcesMissing') }}</span>
              <button
                v-if="missingLegacyDll && allowLocate"
                type="button"
                class="btn btn-xs"
                @click="locate('dx12-library')"
              >
                {{ t('migoto.deployment.goDx12Library') }}
              </button>
              <button
                v-else-if="firstMissingSource"
                type="button"
                class="btn btn-xs"
                @click="inspectSource(firstMissingSource)"
              >
                {{ t('migoto.deployment.goPackages') }}
              </button>
            </li>
            <li v-if="choices.length && !choicesAllReady" class="prerequisite-row">
              <span class="prerequisite-text">{{ t('migoto.deployment.selectChoicesMissing') }}</span>
              <button
                v-if="unmetChoiceNeedsDownload"
                type="button"
                class="btn btn-xs"
                @click="inspectSource(unmetChoiceNeedsDownload.source)"
              >
                {{ t('migoto.deployment.goPackages') }}
              </button>
            </li>
          </ul>
        </div>

        <!-- 已失效的模式可能没有版本字段，仍须保留同一任务的撤销入口。 -->
        <div v-if="fixedDownloads.length || importer.taskId" class="deploy-row">
          <div
            v-if="fixedDownloads.length || (importer.taskId && choices.length && !deployed)"
            class="deploy-choices"
            :class="{ 'deploy-resources': fixedDownloads.length }"
          >
            <div v-for="item in fixedDownloads" :key="item.role" class="deploy-field">
              <span class="field-caption">{{ resourceName(item) }} <bdi v-if="item.version" class="technical">{{ item.version }}</bdi></span>
              <span class="resource-status" :data-tone="resourceTone(fixedStatus(item))" role="status">{{ t(fixedStatus(item)) }}</span>
            </div>
            <div v-for="{ key, name, rows, local } in choices" :key="key" class="deploy-field">
              <label v-if="importer.taskId && !deployed" :for="`${id}-${key}`" class="field-caption">{{ name }}</label>
              <span v-else class="field-caption">{{ name }}</span>
              <span v-if="fixedDownloads.length" class="resource-status" :data-tone="resourceTone(coreStatus)" role="status">{{ t(coreStatus) }}</span>
              <select
                v-if="importer.taskId && !deployed"
                :id="`${id}-${key}`"
                v-model="selections[key]"
                class="select select-sm"
                :disabled="!!requestAction || (!rows?.length && !local)"
              >
                <option value="" disabled>{{ t('migoto.deployment.chooseVersion') }}</option>
                <option v-if="local" :value="manual" :disabled="localPathsModified">{{ t('migoto.deployment.useLocal') }}</option>
                <option v-for="row in rows" :key="row.version" :value="row.version">{{ row.version }}</option>
              </select>
            </div>
          </div>

          <div v-if="importer.taskId" class="deploy-actions">
            <button v-if="!deployed" class="btn btn-sm btn-primary" type="button" :disabled="!deployable" @click="deploy">
              <span v-if="requestAction === 'deploy'" class="loading loading-spinner loading-xs" aria-hidden="true" />
              {{ t('migoto.deployment.deploy') }}
            </button>
            <button v-else class="btn btn-sm btn-soft btn-error" type="button" :disabled="locked || !!requestAction" @click="deploymentDialog?.close(); emit('undeploy', mode)">
              <span v-if="requestAction === 'undeploy'" class="loading loading-spinner loading-xs" aria-hidden="true" />
              {{ t('migoto.deployment.undeploy') }}
            </button>
          </div>
        </div>
      </div>
    </MigotoDialog>
  </section>
</template>

<style scoped>
.migoto-packages, .installation {
  margin-top: var(--section-gap, 23px);
}

.migoto-packages h3 {
  margin: 0;
  font-size: 1rem;
  font-weight: 600;
}

.component-table {
  width: 100%;
  margin-top: 11px;
  table-layout: fixed;
  border: 1px solid var(--appearance-border);
  border-radius: 7px;
  border-spacing: 0;
  border-collapse: separate;
  overflow: hidden;
  line-height: 1.42;
}

.name-col { width: 34%; }
.version-col { width: 21%; }
.action-column { width: 7.5rem; }

.component-table :is(th, td) {
  text-align: start;
  padding: 4px 10px;
  overflow-wrap: anywhere;
  font-size: 0.8125rem;
  color: var(--appearance-muted);
  font-weight: 400;
}

.component-table :is(th, td):first-child {
  padding-inline-start: 16px;
}

.component-table :is(th, td):last-child {
  padding-inline-end: 16px;
  text-align: end;
}

.component-table th {
  height: 32px;
  background: var(--chrome);
  font-size: 0.75rem;
  font-weight: 500;
}

.component-table td {
  height: clamp(43px, 5.4dvh, 52px);
  border-top: 1px solid var(--divider);
}

.component-table td:first-child {
  color: var(--text);
  font-size: 0.875rem;
  font-weight: 500;
}

.component-table tr:hover td {
  background: var(--hover-surface);
}

.component-table .warning {
  color: var(--attention);
}

.version bdi, .mobile-version, .game-path bdi {
  font-family: ui-monospace, monospace;
  font-variant-numeric: tabular-nums;
}

.version small {
  margin-inline-start: 6px;
}

.mobile-version {
  display: none;
}

.deployment-summary, .game-path {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  align-items: center;
  font-size: 0.8125rem;
}

.deployment-summary > span, .game-path {
  color: var(--appearance-muted);
}

.deployment-summary .deployed {
  color: var(--appearance-accent);
}

.deployed::before {
  content: '';
  display: inline-block;
  width: 6px;
  height: 6px;
  margin-inline-end: 7px;
  border-radius: 50%;
  background: currentColor;
  vertical-align: middle;
}

.deployment-summary button {
  margin-inline-start: auto;
}

.game-path {
  flex-wrap: nowrap;
  align-items: baseline;
  margin: 9px 0 0;
}

.game-path bdi {
  flex: 1;
  min-width: 0;
  user-select: text;
  overflow-wrap: anywhere;
  color: var(--text);
}

@container (max-width: 36rem) {
  .version-col, .component-table :is(th, td):nth-child(2) {
    display: none;
  }

  .mobile-version {
    display: block;
    color: var(--appearance-muted);
    font-size: 0.75rem;
  }

  .action-column {
    width: 30%;
  }

  .component-table :is(th, td) {
    padding-inline: 6px;
  }
}

.migoto-packages :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.migoto-packages a.btn {
  text-decoration: none;
}

.migoto-packages :deep(.btn-error.btn-soft:enabled) {
  color: var(--color-error);
  border-color: color-mix(in srgb, var(--color-error) 28%, var(--appearance-border));
}

.migoto-packages :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.deploy-panel {
  display: grid;
  gap: 0.875rem;
}

.block-label,
.field-caption {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
  line-height: 1.4;
}

.source-browser {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.5rem;
  min-inline-size: 0;
}

.deploy-dot {
  inline-size: 0.5rem;
  block-size: 0.5rem;
  flex-shrink: 0;
}

.source-bar {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.45rem;
  min-inline-size: 0;
  padding-block-start: 0.35rem;
  border-block-start: 1px solid var(--appearance-border);
}

.segmented-group {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  gap: 0.3rem;
  padding: 0.2rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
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

.sr-radio,
.sr-only {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}

.package-panels {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.5rem;
  min-inline-size: 0;
}

.package-panel {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.package-panel__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  min-block-size: 2.5rem;
  padding: 0.45rem 0.75rem;
  list-style: none;
  cursor: pointer;
}

.package-panel__head::-webkit-details-marker {
  display: none;
}

.package-panel__heading,
.package-panel__meta {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  min-inline-size: 0;
}

.panel-chevron {
  inline-size: 0.9rem;
  block-size: 0.9rem;
  flex-shrink: 0;
  color: var(--appearance-muted);
  transition: transform 140ms ease;
}

.package-panel[open] .panel-chevron {
  transform: rotate(180deg);
}

.package-panel__title {
  margin: 0;
  font-size: 0.84375rem;
  font-weight: 600;
}

.package-panel__body {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  min-inline-size: 0;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  border-end-start-radius: calc(var(--radius-field) - 1px);
  border-end-end-radius: calc(var(--radius-field) - 1px);
}

.package-alert {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  margin: 0.625rem 0.75rem;
}

.package-empty {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin: 0;
  padding: 0.75rem;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.table-scroll {
  min-inline-size: 0;
  max-block-size: 13.5rem;
  overflow: auto;
}

.table {
  width: 100%;
  margin: 0;
  font-size: 0.8125rem;
}

.table th,
.table td {
  vertical-align: middle;
}

.table thead th {
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
}

.version-cell {
  font-family: ui-monospace, monospace;
  font-weight: 600;
  white-space: nowrap;
}

.meta-cell {
  color: var(--appearance-muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.action-col,
.action-cell {
  text-align: end;
}

.action-cell {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 0.35rem;
}

.package-row-hint {
  flex-basis: 100%;
  text-align: end;
}

.deploy-status {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  padding: 0.55rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.deploy-status__text {
  font-size: 0.84375rem;
  font-weight: 600;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.semantics-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.78125rem;
  line-height: 1.45;
}

.prerequisites-box {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.45rem;
  min-inline-size: 0;
  padding: 0.65rem 0.75rem;
  border: 1px solid color-mix(in srgb, var(--color-warning) 35%, var(--appearance-border));
  border-radius: var(--radius-field);
  background: color-mix(in srgb, var(--color-warning) 7%, var(--appearance-card));
}

.prerequisites-list {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.4rem;
  margin: 0;
  padding: 0;
  list-style: none;
}

.prerequisite-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.4rem 0.75rem;
  min-inline-size: 0;
}

.prerequisite-text {
  font-size: 0.8125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.deploy-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 0.75rem;
  align-items: end;
  min-inline-size: 0;
}

.deploy-choices {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr));
  gap: 0.625rem 0.75rem;
  min-inline-size: 0;
}

.deploy-field {
  display: grid;
  gap: 0.3rem;
  align-content: start;
  min-inline-size: 0;
}

.deploy-field .select {
  inline-size: 100%;
  min-inline-size: 0;
}

.resource-status {
  display: inline-flex;
  align-items: center;
  justify-self: start;
  padding: 0.125rem 0.45rem;
  border-radius: var(--radius-field);
  font-size: 0.75rem;
  font-weight: 600;
  line-height: 1.35;
}

.resource-status[data-tone="ready"] {
  color: var(--color-success);
  background: color-mix(in srgb, var(--color-success) 13%, transparent);
}

.resource-status[data-tone="blocked"] {
  color: var(--color-warning);
  background: color-mix(in srgb, var(--color-warning) 14%, transparent);
}

.resource-status[data-tone="neutral"] {
  color: var(--appearance-muted);
  background: color-mix(in srgb, var(--appearance-muted) 12%, transparent);
}

.deploy-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 0.5rem;
}

.field-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.78125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.field-hint code,
.technical {
  font-family: ui-monospace, monospace;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.badge {
  white-space: nowrap;
}

@container (max-width: 44rem) {
  .deploy-row {
    grid-template-columns: minmax(0, 1fr);
    align-items: stretch;
  }

  .deploy-actions {
    justify-content: flex-start;
  }
}

@container (max-width: 30rem) {
  .segmented-group {
    grid-auto-flow: row;
  }
}

@media (prefers-reduced-motion: reduce) {
  .segmented-option,
  .panel-chevron {
    transition: none;
  }
}
</style>
