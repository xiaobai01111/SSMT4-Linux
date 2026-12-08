<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import 'daisyui/components/status.css'
import 'daisyui/components/table.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import type { DownloadJob } from '@/desktop/bridge'
import { reshadeAddonSource, type MigotoBridge, type MigotoDeployment, type MigotoSnapshot, type MigotoVersion } from '@/features/mods/migoto'
import { formatBytes, jobPhaseKey } from '@/features/downloads/jobs'
import type { MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable } from '@/features/games/migoto'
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
}>()
const emit = defineEmits<{
  deploy: [mode: MigotoMode, packages: MigotoDeployment]
  undeploy: [mode: MigotoMode]
  locate: [target: LocateTarget]
}>()

const t = useUiText()
const jobs = useVersionJobsStore()
const id = useId()
const core = 'xxmi-libs'
const kinds = ['local', 'releases'] as const
type Kind = typeof kinds[number]
type List = { rows?: MigotoVersion[], error?: string }

const states = shallowReactive(new Map<string, Record<Kind, List>>())
const panelOpen = reactive<Record<Kind, boolean>>({ local: false, releases: false })
const sourceBox = useTemplateRef<HTMLElement>('sourceBox')

const tasks = computed(() => {
  const rows = new Map<string, DownloadJob>()
  for (const job of jobs.active) if (job.kind === 'migoto') rows.set(job.releaseId, job)
  return rows
})

const adapter = computed(() => props.importer.dx12?.adapter)
const component = computed(() => props.importer.dx12?.package)
const original = computed(() => props.importer.wwmiDx12)
const reshade = computed(() => original.value?.reshade)
const managedWwmi = computed(() => props.mode === 'wwmi-dx12' && reshade.value ? original.value : undefined)
const dx11 = computed(() => props.mode === 'dx11')
const modeAvailable = computed(() => isMigotoModeAvailable(props.mode, props.importer))
const game = computed(() => `${props.importer.gameId}:${props.importer.id}`)
const selection = shallowRef<{ game: string, id: string }>()

const importerLabel = computed(() => t('migoto.download.package', { importer: props.importer.name }))
const sourceOptions = computed(() => {
  const mode = props.mode
  if (mode === 'dx11') return [
    { id: core, label: t('migoto.download.libraries') },
    { id: props.importer.id, label: importerLabel.value },
  ]
  if (mode === 'wwmi-dx12') return original.value ? [
    { id: original.value.package, label: t('migoto.download.wwmiDx12Original') },
    ...(reshade.value ? [{ id: reshadeAddonSource, label: t('migoto.download.reshadeAddon') }] : []),
    { id: props.importer.id, label: importerLabel.value },
  ] : []
  const registeredAdapter = adapter.value
  if (mode === 'zzmidx12' && registeredAdapter?.id !== mode) return []
  const options: { id: string, label: string }[] = component.value ? [{ id: component.value, label: 'ProjectBunny' }] : []
  if (mode === 'zzmidx12' && registeredAdapter)
    options.push({ id: registeredAdapter.id, label: t('migoto.download.package', { importer: 'ZZMIDX12' }) })
  return options
})

const sourceOption = computed(() => {
  const options = sourceOptions.value
  const selected = selection.value
  return (selected?.game === game.value ? options.find(option => option.id === selected.id) : undefined) ?? options[0]
})
const source = computed(() => sourceOption.value?.id)
const activeAdapter = computed(() => source.value === adapter.value?.id ? adapter.value : undefined)
const activeOriginal = computed(() => source.value === original.value?.package ? original.value : undefined)
const activePin = computed(() => activeOriginal.value ?? (source.value === reshadeAddonSource ? reshade.value : undefined))
const activeComponent = computed(() => !!source.value && source.value === component.value)
const managed = computed(() => activeComponent.value || !!activePin.value)
const pinnedVersion = computed(() => activePin.value?.version ?? (activeComponent.value ? props.importer.dx12?.version : activeAdapter.value?.version))
const active = computed(() => source.value ? states.get(source.value) : undefined)
const downloaded = computed(() => new Map(active.value?.local.rows?.map(item => [item.version, item])))
const taskFor = (version: string) => tasks.value.get(`${source.value}:${version}`)
const managedWwmiPin = computed(() => Boolean(managedWwmi.value && activePin.value))

function latestFailure(matches: (releaseId: string) => boolean) {
  // 账本按任务号倒序；新尝试取消后，不应重新冒出更早的失败。
  const latest = jobs.history.find(job => job.kind === 'migoto' && matches(job.releaseId))
  if (latest?.phase === 'failed') return latest
}

const failedTask = computed(() => managedWwmiPin.value && latestFailure(id => id === `${source.value}:${pinnedVersion.value}`))
let alive = true
const selections = ref<MigotoDeployment>({ library: '', importer: '' })
const manual = '@local'

const localSources = computed(() => sourceOptions.value.map(option => option.id))
const deployed = computed(() => props.mode === 'dx11' ? Boolean(props.importer.deployment) : Boolean(props.importer.dx12Deployments?.includes(props.mode)))
const choices = computed(() => {
  const rows = []
  const { options, id } = props.importer
  if (dx11.value) rows.push({
    key: 'library' as const, source: core, name: t('migoto.download.libraries'), rows: states.get(core)?.local.rows, local: !!options.libraryDirectory.trim(),
  })
  if (dx11.value || props.mode === 'wwmi-dx12') rows.push({
    key: 'importer' as const, source: id, name: importerLabel.value, rows: states.get(id)?.local.rows, local: !!options.packageDirectory.trim(),
  })
  return rows
})

function cached(sourceId: string, pin: { version: string, size?: number, sha256?: string }) {
  return states.get(sourceId)?.local.rows?.some(row => row.version === pin.version
    && (pin.size === undefined || (row.size === pin.size && row.sha256 === pin.sha256)))
}

// 两个固定来源与下载页共用本地收据和任务阶段；旧清单的手动 DLL 没有下载收据。
const wwmiFixed = computed(() => props.mode === 'wwmi-dx12' && original.value ? [
  { source: original.value.package, label: 'migoto.download.wwmiDx12Original', pin: original.value },
  { source: reshadeAddonSource, label: 'migoto.download.reshadeAddon', pin: reshade.value },
] : [])

function pinnedSourceStatus(sourceId: string, pin?: { version: string, size?: number, sha256?: string }, missingManualKey = 'migoto.deployment.manualReShade') {
  if (!pin) return missingManualKey
  const local = states.get(sourceId)?.local
  if (!local?.rows) return local?.error ?? 'migoto.download.loading'
  if (cached(sourceId, pin)) return 'migoto.download.downloaded'
  if (local.rows.some(row => row.version === pin.version)) return 'migoto.download.componentConflict'
  const release = `${sourceId}:${pin.version}`
  const job = tasks.value.get(release) ?? latestFailure(releaseId => releaseId === release)
  return job ? jobPhaseKey(job) : 'migoto.deployment.notDownloaded'
}

function fixedStatus({ source: sourceId, pin }: (typeof wwmiFixed.value)[number]) {
  return pinnedSourceStatus(sourceId, pin)
}

// 状态文字只表达严重程度，不代替文案本身：就绪用成功色，阻塞部署用警告色。
const readyKeys = new Set([
  'migoto.download.downloaded', 'migoto.download.complete', 'migoto.deployment.inDeployment',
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

function statusDotClass(tone: 'ready' | 'blocked' | 'neutral') {
  if (tone === 'ready') return 'status-success'
  if (tone === 'blocked') return 'status-warning'
  return 'status-info'
}

function statusBadgeClass(tone: 'ready' | 'blocked' | 'neutral') {
  if (tone === 'ready') return 'badge-soft badge-success'
  if (tone === 'blocked') return 'badge-soft badge-warning'
  return 'badge-ghost'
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
  const local = states.get(props.importer.id)?.local
  if (!local?.rows) return local?.error ?? 'migoto.download.loading'
  if (choice?.local || local.rows.length) return 'migoto.deployment.awaitingSelection'
  const matches = (releaseId: string) => releaseId.startsWith(`${props.importer.id}:`)
  const job = jobs.active.find(job => job.kind === 'migoto' && matches(job.releaseId)) ?? latestFailure(matches)
  return job ? jobPhaseKey(job) : 'migoto.deployment.notDownloaded'
})

function variableSourceSummary(sourceId: string, hasLocalDir: boolean) {
  const local = states.get(sourceId)?.local
  if (!local?.rows) return { key: local?.error ?? 'migoto.download.loading', params: undefined }
  if (local.rows.length) return { key: 'migoto.download.localVersionsCount', params: { count: local.rows.length } }
  if (hasLocalDir) return { key: props.localPathsModified ? 'migoto.deployment.localUnsaved' : 'migoto.download.localFolderReady', params: undefined }
  const matches = (releaseId: string) => releaseId.startsWith(`${sourceId}:`)
  const job = jobs.active.find(job => job.kind === 'migoto' && matches(job.releaseId)) ?? latestFailure(matches)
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

const readinessItems = computed<ReadinessRow[]>(() => {
  if (!modeAvailable.value) return []
  const { options } = props.importer
  if (dx11.value) {
    const lib = variableSourceSummary(core, !!options.libraryDirectory.trim())
    const pkg = variableSourceSummary(props.importer.id, !!options.packageDirectory.trim())
    return [
      { id: core, label: t('migoto.download.libraries'), fixed: false, statusKey: lib.key, statusParams: lib.params, sourceId: core },
      { id: props.importer.id, label: importerLabel.value, fixed: false, statusKey: pkg.key, statusParams: pkg.params, sourceId: props.importer.id },
    ]
  }
  if (props.mode === 'wwmi-dx12' && original.value) {
    const pkg = variableSourceSummary(props.importer.id, !!options.packageDirectory.trim())
    return [
      {
        id: original.value.package,
        label: t('migoto.download.wwmiDx12Original'),
        version: original.value.version,
        fixed: true,
        statusKey: pinnedSourceStatus(original.value.package, original.value),
        sourceId: original.value.package,
      },
      {
        id: reshadeAddonSource,
        label: t('migoto.download.reshadeAddon'),
        version: reshade.value?.version,
        fixed: true,
        statusKey: pinnedSourceStatus(reshadeAddonSource, reshade.value),
        sourceId: reshade.value ? reshadeAddonSource : undefined,
      },
      { id: props.importer.id, label: importerLabel.value, fixed: false, statusKey: pkg.key, statusParams: pkg.params, sourceId: props.importer.id },
    ]
  }
  const dx12 = props.importer.dx12
  if (!dx12) return []
  const rows: ReadinessRow[] = []
  if (component.value) {
    rows.push({
      id: component.value,
      label: 'ProjectBunny',
      version: dx12.version,
      fixed: true,
      statusKey: pinnedSourceStatus(component.value, { version: dx12.version }),
      sourceId: component.value,
    })
  } else {
    const hasDll = Boolean(options.dx12Library?.trim())
    rows.push({
      id: 'legacy-dx12-dll',
      label: t('migoto.mode.dx12Library'),
      version: dx12.version,
      fixed: true,
      statusKey: !hasDll ? 'migoto.download.localDllMissing' : props.localPathsModified ? 'migoto.deployment.localUnsaved' : 'migoto.download.localDllReady',
      locate: 'dx12-library',
    })
  }
  if (props.mode === 'zzmidx12' && adapter.value) {
    rows.push({
      id: adapter.value.id,
      label: t('migoto.download.package', { importer: 'ZZMIDX12' }),
      version: adapter.value.version,
      fixed: true,
      statusKey: pinnedSourceStatus(adapter.value.id, adapter.value),
      sourceId: adapter.value.id,
    })
  }
  return rows
})

const firstMissingSource = computed(() => {
  const missing = readinessItems.value.find(item => item.sourceId && resourceTone(item.statusKey) === 'blocked')
  return missing?.sourceId ?? sourceOptions.value[0]?.id
})

const fixedResourcesReady = computed(() => {
  if (dx11.value) return true
  if (props.mode === 'wwmi-dx12') {
    const pin = original.value
    return pin && cached(pin.package, pin) && (!pin.reshade || cached(reshadeAddonSource, pin.reshade))
  }
  const { dx12, options } = props.importer
  const pin = adapter.value
  return dx12 && (component.value ? cached(component.value, { version: dx12.version }) : !!options.dx12Library?.trim() && !props.localPathsModified)
    && (props.mode !== 'zzmidx12' || (pin && cached(pin.id, pin)))
})

const choicesAllReady = computed(() => choices.value.every(choiceReady))
const deployable = computed(() => !deployed.value && !props.requestAction && !!props.importer.taskId && !props.deployTargetIssue
  && props.bridgeConfigured && !props.bridgeModified && fixedResourcesReady.value
  && choicesAllReady.value)

function deploy() {
  if (!deployable.value) return
  const packages = { library: '', importer: '' }
  for (const { key } of choices.value) {
    if (selections.value[key] !== manual) packages[key] = selections.value[key]
  }
  emit('deploy', props.mode, packages)
}

const deployStatusDot = computed(() => {
  if (props.requestAction === 'deploy' || props.requestAction === 'undeploy') return 'status-info'
  if (deployed.value) return 'status-success'
  return props.importer.taskId ? 'status-warning' : 'status-neutral'
})

const deploymentStatus = computed(() => {
  if (props.requestAction === 'deploy') return t('migoto.deployment.deploying')
  if (props.requestAction === 'undeploy') return t('migoto.deployment.undeploying')
  const { taskId, deployment, name } = props.importer
  if (!taskId) return t('migoto.deployment.noGameInstall')
  if (!deployed.value) return t('migoto.deployment.notDeployed', { task: taskId })
  if (!dx11.value || !deployment) return t('migoto.deployment.modeDeployed', { task: taskId })
  if (!deployment.library || !deployment.importer) return t('migoto.deployment.legacy', { task: taskId })
  return t('migoto.deployment.deployed', { task: taskId, library: deployment.library, importer: name, version: deployment.importer })
})

const missingLegacyDll = computed(() => !dx11.value && props.mode !== 'wwmi-dx12' && !!props.importer.dx12 && !component.value && !props.importer.options.dx12Library?.trim())

const unmetChoiceNeedsDownload = computed(() => choices.value.find(choice => !choiceReady(choice) && !choice.rows?.length && !choice.local))

function inspectSource(sourceId: string) {
  selection.value = { game: game.value, id: sourceId }
  panelOpen.releases = true
  void nextTick(() => sourceBox.value?.scrollIntoView?.({ block: 'nearest' }))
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
  const dependency = activeOriginal.value?.reshade
  const job = await enqueue(key, row.version)
  if (job && dependency) await enqueue(reshadeAddonSource, dependency.version)
}

async function enqueue(key: string, version: string) {
  const before = states.get(key)?.local
  const job = await jobs.enqueueMigoto(key, version)
  // 原版和 ReShade 都可能返回已结算的任务；完成计数没有变化时也要查本地收据。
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
    <div class="packages-section">
      <header class="section-head">
        <div class="section-head__title">
          <AppIcon name="box" class="section-icon" />
          <h3 :id="`${id}-title`" class="section-title">{{ t('migoto.download.importerPackages') }}</h3>
        </div>
        <span v-if="source" class="badge badge-sm badge-soft badge-info technical">
          <bdi>{{ managed ? `${sourceOption?.label} · ${pinnedVersion}` : activeAdapter ? t('migoto.download.pinnedAdapter', { version: activeAdapter.version }) : importer.repo }}</bdi>
        </span>
      </header>

      <div v-if="readinessItems.length" class="readiness-block">
        <span class="block-label">{{ t('migoto.download.readinessTitle') }}</span>
        <ul class="readiness-list">
          <li v-for="item in readinessItems" :key="item.id" class="readiness-row">
            <div class="readiness-row__main">
              <span class="status readiness-dot" :class="statusDotClass(resourceTone(item.statusKey))" aria-hidden="true" />
              <span class="readiness-row__name">{{ item.label }}</span>
              <span v-if="item.version" class="badge badge-xs badge-ghost technical">
                <bdi dir="ltr">{{ item.version }}</bdi>
              </span>
              <span v-if="item.fixed" class="badge badge-xs badge-ghost">{{ t('migoto.download.fixedVersionTag') }}</span>
            </div>
            <div class="readiness-row__actions">
              <span class="badge badge-sm" :class="statusBadgeClass(resourceTone(item.statusKey))">
                {{ t(item.statusKey, item.statusParams) }}
              </span>
              <button
                v-if="item.sourceId"
                type="button"
                class="btn btn-xs btn-ghost"
                @click="inspectSource(item.sourceId)"
              >
                {{ t('migoto.download.manageSource') }}
              </button>
              <button
                v-else-if="item.locate && allowLocate"
                type="button"
                class="btn btn-xs btn-ghost"
                @click="emit('locate', item.locate)"
              >
                {{ t('migoto.deployment.goDx12Library') }}
              </button>
            </div>
          </li>
        </ul>
      </div>

      <div v-if="source" ref="sourceBox" class="source-browser">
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
                          <p v-if="managedWwmiPin && activeOriginal" class="field-hint package-row-hint">{{ t('migoto.download.supplementReShadeHint') }}</p>
                        </template>
                        <span v-else-if="!canDownload(row)" class="badge badge-sm badge-ghost">
                          {{ t('migoto.download.unavailable') }}
                        </span>
                        <span v-else-if="downloaded.has(row.version)" class="badge badge-sm badge-soft badge-warning">
                          {{ t('migoto.download.componentConflict') }}
                        </span>
                        <template v-else-if="taskFor(row.version)">
                          <p v-if="managedWwmiPin" class="field-hint package-row-hint">{{ t(jobPhaseKey(taskFor(row.version)!)) }}</p>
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
    </div>

    <section class="deploy-panel" :aria-labelledby="`${id}-deploy`">
      <header class="deploy-panel__head">
        <div class="section-head__title">
          <AppIcon name="layers" class="section-icon" />
          <h4 :id="`${id}-deploy`" class="section-title">{{ t('migoto.deployment.title') }}</h4>
        </div>
        <span v-if="importer.taskId" class="badge badge-xs badge-ghost technical">#{{ importer.taskId }}</span>
      </header>

      <div class="deploy-status" role="status">
        <span class="status deploy-dot" :class="deployStatusDot" aria-hidden="true" />
        <span class="deploy-status__text">{{ deploymentStatus }}</span>
      </div>

      <p class="semantics-hint">{{ t('migoto.deployment.semanticsHint') }}</p>

      <p v-if="deployed && !modeAvailable" class="alert alert-soft alert-warning">
        {{ t('migoto.deployment.unavailableNotice') }}
      </p>

      <div
        v-if="importer.taskId && !deployed && (deployTargetIssue || bridgeModified || !bridgeConfigured || localPathsModified || (!wwmiFixed.length && !fixedResourcesReady) || (choices.length && !choicesAllReady))"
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
              @click="emit('locate', bridgeModified ? 'save' : 'bridge')"
            >
              {{ t(bridgeModified ? 'migoto.deployment.goSaveDraft' : 'migoto.deployment.goBridge') }}
            </button>
          </li>
          <li v-if="localPathsModified" class="prerequisite-row">
            <span class="prerequisite-text">{{ t('migoto.deployment.localUnsaved') }}</span>
            <button v-if="allowLocate" type="button" class="btn btn-xs" @click="emit('locate', 'save')">
              {{ t('migoto.deployment.goSaveDraft') }}
            </button>
          </li>
          <li v-if="!wwmiFixed.length && !fixedResourcesReady" class="prerequisite-row">
            <span class="prerequisite-text">{{ t('migoto.deployment.resourcesMissing') }}</span>
            <button
              v-if="missingLegacyDll && allowLocate"
              type="button"
              class="btn btn-xs"
              @click="emit('locate', 'dx12-library')"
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

      <!-- 字段与动作同一行：按钮紧邻它控制的版本选择，不再掉到下一行。
           已部署时没有可选字段，但取消部署仍须可见，所以这一行按任务号而非字段渲染。 -->
      <div v-if="wwmiFixed.length || importer.taskId" class="deploy-row">
        <div
          v-if="wwmiFixed.length || (importer.taskId && choices.length && !deployed)"
          class="deploy-choices"
          :class="{ 'deploy-resources': wwmiFixed.length }"
        >
          <div v-for="item in wwmiFixed" :key="item.source" class="deploy-field">
            <span class="field-caption">{{ t(item.label) }} <bdi v-if="item.pin" class="technical">{{ item.pin.version }}</bdi></span>
            <span class="resource-status" :data-tone="resourceTone(fixedStatus(item))" role="status">{{ t(fixedStatus(item)) }}</span>
          </div>
          <div v-for="{ key, name, rows, local } in choices" :key="key" class="deploy-field">
            <label v-if="importer.taskId && !deployed" :for="`${id}-${key}`" class="field-caption">{{ name }}</label>
            <span v-else class="field-caption">{{ name }}</span>
            <span v-if="wwmiFixed.length" class="resource-status" :data-tone="resourceTone(coreStatus)" role="status">{{ t(coreStatus) }}</span>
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
          <button v-else class="btn btn-sm btn-soft btn-error" type="button" :disabled="!!requestAction" @click="emit('undeploy', mode)">
            <span v-if="requestAction === 'undeploy'" class="loading loading-spinner loading-xs" aria-hidden="true" />
            {{ t('migoto.deployment.undeploy') }}
          </button>
        </div>
      </div>
    </section>
  </section>
</template>

<style scoped>
.migoto-packages {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.875rem;
  min-inline-size: 0;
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

.packages-section,
.deploy-panel {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.75rem;
  min-inline-size: 0;
  padding: 0.9375rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
}

.section-head,
.deploy-panel__head {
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

.block-label,
.field-caption {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
  line-height: 1.4;
}

.readiness-block,
.source-browser {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.5rem;
  min-inline-size: 0;
}

.readiness-list {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  margin: 0;
  padding: 0;
  list-style: none;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.readiness-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.45rem 0.75rem;
  min-inline-size: 0;
  padding: 0.55rem 0.75rem;
  border-block-end: 1px solid color-mix(in srgb, var(--appearance-border) 72%, transparent);
}

.readiness-row:last-child {
  border-block-end: 0;
}

.readiness-row__main,
.readiness-row__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.45rem;
  min-inline-size: 0;
}

.readiness-row__name {
  font-size: 0.84375rem;
  font-weight: 600;
}

.readiness-dot,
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
