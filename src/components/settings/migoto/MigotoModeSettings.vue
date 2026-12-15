<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import MigotoDialog from './MigotoDialog.vue'
import MigotoEnableDialog from '@/components/games/MigotoEnableDialog.vue'
import { gameErrorKey } from '@/features/games/error'
import GamePathInput from '@/components/games/GamePathInput.vue'
import MigotoCheckReport from '@/components/games/MigotoCheckReport.vue'
import MigotoModePicker from '@/components/games/MigotoModePicker.vue'
import FilePathText from '@/components/common/FilePathText.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { loaderFor, loaderIds, loaderPolicy, runtimePaths, type MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable, migotoCapability, migotoDeployed, migotoImporterLabel } from '@/features/games/migoto'
import { hasLoaderAssignment, patchDesktopProfile, profileDefaults, readProfileSnapshot, type GameProfile } from '@/features/games/profile'
import { loaderLabel } from '@/features/mods/managers'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{
  importer: MigotoSnapshot['importers'][number]
  modes?: readonly MigotoMode[]
  globalDisabled?: boolean
  bridgeConfigured: boolean
  bridgeUnsaved: boolean
  packageUnsaved: boolean
  draftModified: boolean
  advancedSummary: string
  disabled: boolean
}>()
const emit = defineEmits<{ locate: [target: 'save'], refresh: [], cleanup: [cause: unknown] }>()
const preview = defineModel<{ base: MigotoMode, mode: MigotoMode, force?: boolean }>('preview')
const library = defineModel<string>('library', { required: true })

defineSlots<{
  configuration?: (props: { mode: MigotoMode }) => unknown
  environment: (props: { mode: MigotoMode }) => unknown
  directories: (props: { mode: MigotoMode }) => unknown
  advanced: (props: { mode: MigotoMode }) => unknown
}>()

const t = useUiText()
const id = useId()
const jobs = useVersionJobsStore()
const bridge = window.ssmt4Desktop?.gameProfiles
const { gameId, gameName } = props.importer
const canReadProfile = Boolean(bridge && gameName)
const defaults = profileDefaults(gameId, gameName ?? gameId)
const profile = shallowRef<GameProfile>()
const assigned = ref(false)
// 浏览其他管理页时仅选择本页的展示模式，不修改档案中真正用于启动的模式。
function pageMode(saved: MigotoMode) {
  return !props.modes || props.modes.includes(saved) ? saved : props.modes[0]
}

// 登记游戏先确认档案中的模式，避免资源包先按默认 DX11 请求。
const mode = ref<MigotoMode | undefined>(canReadProfile ? undefined : pageMode(defaults.launch.migotoMode))
// 编辑 DX 版本只改变待保存的启动选项，当前面板的组件和依赖始终属于所选加载器。
function rendererFor(selected: MigotoMode, forced: boolean) {
  return forced ? loaderFor(selected).graphicsApi : 'auto'
}
const renderer = ref('auto')
// 按声明生成版本列表，独立模式即使共享版本也只占一个渲染选项。
const renderers = computed(() => [...new Set(loaderIds.map(id => loaderFor(id).graphicsApi))].map(api => ({
  api, supported: props.importer.capabilities?.some(item => loaderFor(item.mode).graphicsApi === api),
})))
const rendererChanged = computed(() => {
  const launch = profile.value?.launch
  return !!props.modes && !!launch && renderer.value !== rendererFor(launch.migotoMode, launch.forceRenderer)
})
const launchMode = computed(() => {
  if (!rendererChanged.value) return mode.value
  const saved = profile.value?.launch.migotoMode
  if (renderer.value === 'auto') return saved
  const candidates = props.importer.capabilities?.filter(item => loaderFor(item.mode).graphicsApi === renderer.value) ?? []
  return candidates.find(item => item.mode === mode.value)?.mode
    ?? candidates.find(item => item.mode === saved)?.mode ?? candidates[0]?.mode
})
const loading = ref(false), saving = ref(false), loadFailure = ref('')
const dx12LibraryBox = useTemplateRef<HTMLElement>('dx12LibraryBox')

let active = true
onScopeDispose(() => { active = false })

const native = computed(() => profile.value?.runtime.mode === 'native')
const capability = computed(() => migotoCapability(mode.value, props.importer))
const modeUnavailable = computed(() => !capability.value)
const modeDependencies = computed(() => capability.value?.dependencies ?? [])
const fileDependency = computed(() => modeDependencies.value.find(item => loaderPolicy.roles[item.role]?.manual === 'file'))
const filePresentation = computed(() => fileDependency.value && loaderPolicy.roles[fileDependency.value.role])

function resourceValue(path: string[]) {
  return path.reduce<unknown>((value, field) => value && typeof value === 'object' && Object.hasOwn(value, field)
    ? (value as Record<string, unknown>)[field] : undefined, props.importer)
}

const statusNotes = computed(() => Object.values(loaderPolicy.statuses).flatMap(status => {
  const version = resourceValue([status.field, 'version'])
  return typeof version === 'string' ? [{ hint: status.hint, version }] : []
}))

const evidence = computed(() => modeDependencies.value.flatMap(dependency => {
  const style = loaderPolicy.roles[dependency.role]
  const verification = style?.verification
  if (!verification) return []
  const version = resourceValue([...verification.field, 'version'])
  const sha256 = resourceValue([...verification.field, 'sha256'])
  if (typeof version !== 'string' || typeof sha256 !== 'string') return []
  const companion = modeDependencies.value.some(item => item.role === style.companion && item.source)
  return [{
    role: dependency.role,
    version,
    sha256,
    label: verification.label,
    digest: verification.digest,
    hint: dependency.source ? verification.managedHint ?? verification.hint : verification.hint,
    companionHint: companion ? verification.companionHint : undefined,
  }]
}))
const packageUnsaved = computed(() => evidence.value.some(item => loaderPolicy.roles[item.role]?.companion)
  && !deployed.value && props.packageUnsaved)
const deployed = computed(() => migotoDeployed(mode.value, props.importer))
const stale = computed(() => !!mode.value && props.importer.staleDeployments?.includes(mode.value))
const browsingDifferentMode = computed(() => Boolean(profile.value && mode.value && mode.value !== profile.value.launch.migotoMode))
const otherMode = computed(() => !!props.modes && browsingDifferentMode.value)
// 未分配时也应能直接选择表单中的默认项，不要求先启用再关闭或强制渲染版本。
const canAssign = computed(() => !!props.modes && (!assigned.value || browsingDifferentMode.value))

const pathsUnsaved = computed(() => props.bridgeUnsaved || packageUnsaved.value
  || (!!fileDependency.value && !fileDependency.value.source && library.value !== (props.importer.options.dx12Library ?? '')))

const { result, failure, pending, needsRecheck, check, available } = useMigotoCheck(() => {
  const saved = profile.value, selected = mode.value
  // 检测读取已保存的 Bridge 和运行库，未保存的路径不能沿用旧检测结果。
  if (!saved || !selected || pathsUnsaved.value || modeUnavailable.value) return
  const { importer } = props
  // 只有当前模式声明的固定来源发布后才过期；手动路径由上方草稿检查处理。
  const publications = jobs.migotoPublications
  const publication = capability.value?.dependencies.reduce((total, { source, version }) =>
    total + (source && version ? publications[`${source}:${version}`] ?? 0 : 0), 0)
  return { gameId: importer.gameId, importer, publication, profile: { ...saved, launch: { ...saved.launch, migotoMode: selected } } }
})

const busy = computed(() => props.disabled || saving.value || loading.value)
const enabled = computed(() => !!profile.value?.launch.migotoEnabled)
const enabledHere = computed(() => enabled.value && !otherMode.value)
const canSave = computed(() => !busy.value && !!profile.value && !enabled.value && !native.value
  && (rendererChanged.value ? !!launchMode.value : !modeUnavailable.value && (canAssign.value || browsingDifferentMode.value)))
const canToggle = computed(() => !busy.value && !!profile.value && !rendererChanged.value && (enabledHere.value
  || (!props.globalDisabled && !native.value && !modeUnavailable.value && !props.draftModified && !!props.importer.taskId
    && (!!props.modes || !browsingDifferentMode.value))))
const enabling = ref(false)
type Panel = InstanceType<typeof MigotoDialog>
const disableDialog = useTemplateRef<Panel>('disableDialog')
const modeDialog = useTemplateRef<Panel>('modeDialog')
const filesDialog = useTemplateRef<Panel>('filesDialog')
const advancedDialog = useTemplateRef<Panel>('advancedDialog')
const checkDialog = useTemplateRef<Panel>('checkDialog')

// 从原生库进入时，等目标游戏档案和弹窗都就绪再打开。普通导航不改动用户的查看位置。
const route = useRoute()
if (route?.query.game === gameId && route.query.panel === 'advanced') {
  watch(advancedDialog, panel => {
    if (mode.value && loaderFor(mode.value).manager === route.query.section) panel?.open()
  }, { once: true, flush: 'post' })
}

// 只展示当前检测的状态。路径有改动或依赖刚更新时，不沿用上次通过的结论。
const checkSummary = computed(() => {
  if (!profile.value || !available || modeUnavailable.value) return 'migoto.panel.unavailable'
  if (pathsUnsaved.value) return 'migoto.panel.applyFirst'
  if (pending.value) return 'migoto.check.pending'
  if (needsRecheck.value) return 'migoto.panel.recheck'
  if (failure.value) return 'migoto.panel.checkFailed'
  if (!result.value) return 'migoto.panel.unchecked'
  return result.value.ready ? 'settings.dependencies.available' : 'migoto.panel.notReady'
})

const nextStepMessage = computed(() => {
  if (native.value) return t('migoto.mode.nativeHint')
  if (props.globalDisabled) return t('migoto.global.disabled') + ' · ' + t('migoto.global.description')
  if (rendererChanged.value) return t('migoto.renderer.hint')
  if (!profile.value) return t('migoto.mode.profileUnavailable')
  if (stale.value) return t('migoto.workspace.nextUnavailableDeployed')
  if (modeUnavailable.value) return t(deployed.value ? 'migoto.workspace.nextUnavailableDeployed' : 'migoto.workspace.nextUnavailable')
  if (otherMode.value) return t(enabled.value ? 'migoto.manager.activeElsewhere' : 'migoto.manager.savedElsewhere', {
    mode: loaderLabel(profile.value.launch.migotoMode, props.importer),
  })
  if (browsingDifferentMode.value && enabled.value) return t('migoto.mode.changeHint')
  if (browsingDifferentMode.value && canSave.value) return t('migoto.workspace.nextSaveMode')
  if (!props.importer.taskId) return t('migoto.workspace.nextInstallGame')
  if (!props.bridgeConfigured && !props.bridgeUnsaved) return t('migoto.workspace.nextConfigureBridge')
  if (pathsUnsaved.value || props.draftModified) return t('migoto.workspace.nextSaveDraft')
  if (!deployed.value) return t('migoto.workspace.nextDeploy')
  if (needsRecheck.value) return t('migoto.workspace.nextRecheck')
  if (profile.value && !profile.value.launch.migotoEnabled) return t('migoto.workspace.nextEnableInGame')
  if (result.value?.ready) return t('migoto.workspace.nextReady')
  if (result.value && !result.value.ready) return t('migoto.workspace.nextCheckIssues')
  return t('migoto.workspace.nextCheckDependencies')
})

function focusLibrary() {
  modeDialog.value?.open()
  dx12LibraryBox.value?.scrollIntoView?.({ block: 'center' })
  dx12LibraryBox.value?.querySelector<HTMLInputElement>('input')?.focus()
}

async function toggle(event: Event) {
  const input = event.target as HTMLInputElement
  input.checked = enabledHere.value
  if (!canToggle.value) return
  if (enabledHere.value) return disableDialog.value?.open()

  // 另一个入口可能已更换加载器。确认文案、预检和提交都要基于刚读回的同一份档案。
  const target = mode.value
  if (props.modes) {
    if (!await load()) return
    mode.value = target
  }
  if (canToggle.value && !enabledHere.value) enabling.value = true
}

function reset() {
  const launch = profile.value?.launch
  if (!launch) return
  renderer.value = rendererFor(launch.migotoMode, launch.forceRenderer)
  mode.value = pageMode(launch.migotoMode)
}

// 只记录主动修改，浏览其他加载器不会把页面默认模式变成待保存的启动选项。
watch([profile, mode, renderer], ([saved, selected]) => {
  if (!saved || !selected) return
  const changed = selected !== pageMode(saved.launch.migotoMode) || rendererChanged.value
  preview.value = changed && !enabled.value && !native.value && launchMode.value
    ? { base: saved.launch.migotoMode, mode: launchMode.value, force: renderer.value !== 'auto' } : undefined
})

// 列表只显示当前游戏读回的开关，无须为未选择的游戏批量请求档案。
const activeLaunch = computed(() => profile.value?.launch)
// 由菜单自动选中的模式只能显式设为启动模式，保存桥接器路径不能顺带切换游戏模式。
const canApplyMode = computed(() => canSave.value && !!preview.value)
defineExpose({ focusLibrary, saving, canSave: canApplyMode, activeLaunch, reset, load, saveMode: () => saveProfile() })

async function load() {
  if (!canReadProfile || loading.value) return
  loading.value = true
  loadFailure.value = ''
  try {
    const { expected, profile: stored } = await readProfileSnapshot(gameId, defaults)
    // 游戏选择改变会卸载此卡；旧档案回执不能恢复工作区。
    if (!active) return
    assigned.value = hasLoaderAssignment(expected)
    profile.value = stored
    const draft = preview.value
    const restore = draft?.base === stored.launch.migotoMode && !stored.launch.migotoEnabled && !native.value
      && isMigotoModeAvailable(draft.mode, props.importer)
    if (restore) {
      renderer.value = rendererFor(draft.mode, draft.force ?? stored.launch.forceRenderer)
      mode.value = pageMode(draft.mode)
    } else reset()
    return true
  } catch (cause) {
    if (active) loadFailure.value = handledFailure('profile_read', cause, { notice: 'game.profile.readFailed', gameId })
  } finally {
    if (active) loading.value = false
  }
}

async function saveProfile(toggleTo?: boolean, nextMode = launchMode.value) {
  const checked = profile.value
  if (!bridge || !checked || !nextMode || !(toggleTo === undefined ? canSave.value : canToggle.value)) return
  if (props.modes && toggleTo && nextMode !== mode.value) return
  saving.value = true
  try {
    // 关闭时保留已保存的模式，即便用户正在查看另一份已失效的部署。
    const patch = toggleTo === false ? { migotoEnabled: false }
      : toggleTo ? { migotoEnabled: true, migotoMode: nextMode }
        : { migotoMode: nextMode, ...(rendererChanged.value && { forceRenderer: renderer.value !== 'auto' }) }
    const saved = await patchDesktopProfile(gameId, { defaults, base: checked }, patch)
    if (!active) return
    assigned.value = saved.assigned
    profile.value = saved.profile
    reset()
    if (saved.conflict) {
      showNotification('warning', t('migoto.mode.title'), t('migoto.check.profileChanged'))
      return
    }
    if (toggleTo !== undefined || props.modes) emit('refresh')
    if (saved.warning) showNotification('warning', t('migoto.mode.title'), t(saved.warning))
    else if (toggleTo === undefined) showNotification('success', t('migoto.mode.title'), t('migoto.mode.saved'))
    modeDialog.value?.close()
  } catch (cause) {
    if (!active) return
    const key = gameErrorKey(cause)
    if (key === 'migoto.cleanup.partial' || key === 'migoto.cleanup.kept') {
      emit('cleanup', cause)
      if (key === 'migoto.cleanup.partial') await load()
    } else {
      showNotification('error', t('migoto.mode.title'), t(handledFailure('profile_save', cause, {
        notice: configReadOnlyNotice(cause) ?? 'game.profile.desktopSaveFailed', gameId,
      })))
    }
  } finally {
    if (active) saving.value = false
  }
}

useFeedbackNotice(() => loadFailure.value ? {
  type: 'error', title: t('migoto.mode.title'), text: t(loadFailure.value),
  action: { label: t('settings.retry'), run: load, disabled: () => loading.value },
} : undefined)
useInitialPageLoad(() => loading.value)
onMounted(load)
</script>

<template>
  <template v-if="loading && !mode">
    <p class="loading-hint initial-loading-hint" role="status">{{ t('game.common.loading') }}</p>
    <SettingsPageSkeleton inline :rows="2" />
  </template>

  <div v-if="mode" class="unified-workspace">
    <div class="game-heading">
      <h3>{{ gameName ?? gameId }}</h3>
      <label class="workspace-switch">
        {{ t(modes ? 'migoto.manager.enable' : 'migoto.panel.enable') }}
        <input type="checkbox" class="toggle toggle-sm toggle-primary" role="switch" :checked="enabledHere"
          :aria-describedby="`${id}-hint`" :disabled="!canToggle" @change="toggle" />
      </label>
      <p :id="`${id}-hint`" aria-live="polite">
        {{ nextStepMessage }}
        <button v-if="canAssign && canSave && !rendererChanged" type="button" class="text-action" @click="saveProfile()">
          {{ t('migoto.manager.useMode', { mode: migotoImporterLabel(mode, importer) }) }}
        </button>
      </p>
    </div>

    <details class="runtime-source">
      <summary>
        {{ t('migoto.mode.requirements', { api: loaderFor(mode).graphicsApi.toUpperCase(),
          components: loaderFor(mode).required.join(' · ') || t('migoto.mode.noComponents') }) }}
      </summary>
      <code dir="ltr">{{ gameId }} · sources.toml [runtime]</code>
      <code dir="ltr">Runtime/{{ runtimePaths.loaders }} [{{ mode }}]</code>
      <code dir="ltr">Runtime/{{ runtimePaths.environment }} [[graphics.components]]</code>
    </details>

    <MigotoEnableDialog v-if="enabling && profile" :game-id="gameId" :profile="profile" :importer="importer" :target-mode="modes ? mode : undefined"
      @confirm="saveProfile(true, $event)" @closed="enabling = false" />
    <MigotoDialog ref="disableDialog" :title="t('migoto.panel.disableGame')" :confirm="t('migoto.panel.disableGame')"
      @confirm="saveProfile(false)">
      {{ t('migoto.panel.disableImpact', { game: gameName ?? gameId }) }}
    </MigotoDialog>

    <div class="basic-options">
      <div v-if="modes" class="basic-setting">
        <label :for="`${id}-renderer`">{{ t('migoto.renderer.title') }}</label>
        <select :id="`${id}-renderer`" v-model="renderer" class="control" :title="t('migoto.renderer.hint')" :disabled="busy || !profile || enabled || native">
          <option value="auto">{{ t('migoto.renderer.auto') }}</option>
          <option v-for="item in renderers" :key="item.api" :value="item.api" :disabled="!item.supported">
            {{ item.api.toUpperCase() }}
          </option>
        </select>
      </div>
      <div v-if="!modes || loaderFor(mode).protocol !== 'importer'" class="basic-setting">
        <span>{{ t('migoto.panel.importer') }}</span>
        <button type="button" class="control mode-button" aria-haspopup="dialog" :disabled="busy || rendererChanged" @click="modeDialog?.open()">
          <bdi>{{ migotoImporterLabel(mode, importer) }}</bdi>
          <AppIcon name="chevron" />
        </button>
      </div>
      <slot name="configuration" :mode="mode" />
    </div>

    <MigotoDialog v-if="!modes || loaderFor(mode).protocol !== 'importer'" ref="modeDialog" editing icon="layers" :title="t('migoto.mode.title')" :context="gameName ?? gameId">
      <section class="importer-settings">
        <MigotoModePicker v-model="mode" class="mode-picker" :choices="modes" :importer="importer" :disabled="busy" selected-hints inspect-deployments />

        <p v-if="native" class="field-hint">{{ t('migoto.mode.nativeHint') }}</p>
        <p v-else-if="otherMode && enabled" class="field-hint">{{ nextStepMessage }}</p>
        <p v-else-if="!modes && enabled" class="field-hint">{{ t('migoto.mode.changeHint') }}</p>
        <p v-else-if="!canReadProfile" class="field-hint">{{ t('migoto.mode.profileUnavailable') }}</p>
        <template v-if="!modes">
          <p v-for="{ hint, version } in statusNotes" :key="hint" class="mode-note">{{ t(hint, { version }) }}</p>
        </template>
        <template v-for="item in evidence" :key="item.role">
          <p v-if="item.companionHint" class="mode-note">{{ t(item.companionHint) }}</p>
        </template>

        <div v-if="filePresentation && !fileDependency?.source" ref="dx12LibraryBox" class="mode-specific-panel">
          <GamePathInput v-model="library" :label="t(filePresentation.label ?? 'migoto.mode.dx12Library')" kind="file" :described-by="`${id}-library-hint`" />
          <p v-if="filePresentation.detail" :id="`${id}-library-hint`" class="field-hint">{{ t(filePresentation.detail) }}</p>
        </div>
        <dl v-else-if="fileDependency && importer.options.dx12Library" class="legacy-path">
          <dt>{{ t('migoto.mode.legacyLibrary') }}</dt>
          <dd><FilePathText :path="importer.options.dx12Library" /></dd>
        </dl>

        <details v-if="evidence.length" class="collapse collapse-arrow disclosure verification-disclosure">
          <summary class="collapse-title verification-summary">
            <span>{{ t('migoto.mode.verificationDetails') }}</span>
            <span class="verification-badges">
              <span v-for="item in evidence" :key="item.role" class="badge badge-xs badge-ghost technical"><bdi dir="ltr">{{ item.version }}</bdi></span>
            </span>
          </summary>
          <div class="collapse-content verification-content">
            <template v-for="item in evidence" :key="item.role">
              <p v-if="item.hint && !item.companionHint" class="field-hint">{{ t(item.hint) }}</p>
            </template>
            <div class="release-grid">
              <dl v-for="item in evidence" :key="item.role" class="release">
                <dt>{{ t(item.label) }}</dt>
                <dd class="badge badge-sm badge-ghost"><bdi dir="ltr">{{ item.version }}</bdi></dd>
                <dt class="digest-label">{{ item.digest && (evidence.length > 1 || !fileDependency) ? t(item.digest) : 'SHA-256' }}</dt>
                <dd class="digest"><bdi dir="ltr">{{ item.sha256 }}</bdi></dd>
              </dl>
            </div>
          </div>
        </details>
      </section>
      <template #actions="{ close }">
        <span v-if="profile" class="mode-record" role="status">
          <template v-if="browsingDifferentMode">
            {{ t('migoto.workspace.browsingDiffHint', {
              browsing: migotoImporterLabel(mode, importer),
              saved: migotoImporterLabel(profile.launch.migotoMode, importer),
            }) }}
          </template>
          <template v-else>{{ t('migoto.mode.savedMode', { mode: migotoImporterLabel(profile.launch.migotoMode, importer) }) }}</template>
        </span>
        <button type="button" class="btn btn-sm" @click="close">{{ t('migoto.mode.back') }}</button>
        <button v-if="profile && (!modes || !enabled)" type="button" class="btn btn-sm btn-primary" :disabled="!canSave" @click="saveProfile()">
          {{ t('migoto.mode.save') }}
        </button>
      </template>
    </MigotoDialog>

    <slot name="environment" :mode="mode" />

    <div class="more-options">
      <button type="button" aria-haspopup="dialog" :aria-label="t('migoto.panel.advanced')"
        :title="t(loaderFor(mode).protocol === 'importer' ? 'migoto.panel.advancedHint' : 'migoto.panel.argumentsHint')"
        :aria-describedby="`${id}-advanced-summary`" @click="advancedDialog?.open()">
        <span class="option-name"><AppIcon name="settings" />{{ t('migoto.panel.advanced') }}</span>
        <span :id="`${id}-advanced-summary`" class="option-summary">
          {{ advancedSummary }}
        </span>
        <AppIcon name="chevron" />
      </button>
      <button type="button" aria-haspopup="dialog" :aria-label="t('migoto.panel.files')"
        :title="t(!importer.taskId ? 'migoto.assets.noTask' : loaderFor(mode).protocol === 'importer' ? 'migoto.panel.filesHint' : 'migoto.panel.modFilesHint')"
        :aria-describedby="`${id}-files-summary`" :disabled="!capability?.workspace" @click="filesDialog?.open()">
        <span class="option-name"><AppIcon name="folder" />{{ t('migoto.panel.files') }}</span>
        <span :id="`${id}-files-summary`" class="option-summary">
          {{ capability?.workspace ? t('migoto.panel.workspace', { api: capability.workspace.toUpperCase() }) : t('migoto.panel.unavailable') }}
        </span>
        <AppIcon name="chevron" />
      </button>
      <button type="button" aria-haspopup="dialog" :aria-label="t('settings.dependencies.title')" :title="t('migoto.panel.checkHint')"
        :aria-describedby="`${id}-check-summary`" :disabled="!profile && available" @click="checkDialog?.open()">
        <span class="option-name"><AppIcon name="shield" />{{ t('settings.dependencies.title') }}</span>
        <span :id="`${id}-check-summary`" class="option-summary" :class="{ ready: result?.ready, attention: failure || needsRecheck || result?.ready === false }" aria-live="polite">
          {{ t(checkSummary) }}
        </span>
        <AppIcon name="chevron" />
      </button>
    </div>
    <MigotoDialog ref="checkDialog" icon="shield" :context="gameName ?? gameId" :title="t('settings.dependencies.title')">
      <section class="mode-check">
        <div class="check-actions">
          <strong>{{ migotoImporterLabel(mode, importer) }}</strong>
          <span v-if="checkSummary === 'migoto.panel.unchecked' || (available && modeUnavailable)" role="status">
            {{ t(checkSummary) }}
          </span>
          <button v-if="profile" type="button" class="btn btn-sm btn-primary"
            :disabled="!available || busy || pending || pathsUnsaved || modeUnavailable" @click="check">
            <AppIcon name="refresh" />{{ t('migoto.check.recheck') }}
          </button>
        </div>

        <p v-if="needsRecheck" class="mode-note" role="status">{{ t('migoto.check.componentPublished') }}</p>

        <div v-if="pathsUnsaved" class="mode-note mode-note--action">
          <span>{{ t(packageUnsaved ? 'migoto.check.saveWwmiPackageFirst' : 'migoto.check.saveLibraryFirst') }}</span>
          <button type="button" class="btn btn-xs" @click="checkDialog?.close(); emit('locate', 'save')">
            {{ t('migoto.deployment.goSaveDraft') }}
          </button>
        </div>

        <MigotoCheckReport class="check-report" :available="available" :result="result" :failure="failure" :pending="pending" />
      </section>
    </MigotoDialog>
    <MigotoDialog ref="filesDialog" icon="folder" :context="gameName ?? gameId" :title="t('migoto.panel.files')">
      <slot name="directories" :mode="mode" />
    </MigotoDialog>
    <MigotoDialog ref="advancedDialog" editing :title="t('migoto.panel.advanced')">
      <slot name="advanced" :mode="mode" />
    </MigotoDialog>
  </div>
</template>

<style scoped>
.loading-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

/* 入口先吸收余高，达到合适的行高后再将余量分摊给各分区。 */
.unified-workspace {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  min-width: 0;
}

.runtime-source {
  margin: 4px 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.65;
}

.runtime-source summary {
  cursor: pointer;
}

.runtime-source code {
  display: block;
  overflow-wrap: anywhere;
}

.game-heading {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: center;
  gap: 5px 14px;
}

.game-heading h3 {
  margin: 0;
  font-size: 1.4375rem;
  font-weight: 640;
  line-height: 1.4;
  overflow-wrap: anywhere;
}

.game-heading p {
  grid-column: 1 / -1;
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.6;
}

.basic-options {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  align-items: center;
  margin-top: var(--section-gap);
  border-block: 1px solid var(--appearance-border);
  padding: clamp(8px, 4dvh - 22px, 16px) 0;
}

.basic-setting:not(:only-child) {
  padding-inline-end: var(--option-gap);
}

.mode-button {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  overflow-wrap: anywhere;
}

.mode-button svg, .more-options svg {
  width: 15px;
  height: 15px;
  flex: none;
  color: var(--appearance-muted);
}

.more-options {
  display: grid;
  grid-auto-rows: 1fr;
  flex: 1 0 auto;
  max-block-size: 13.5rem;
  margin-top: var(--section-gap);
  border-top: 1px solid var(--appearance-border);
}

.more-options button {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, auto) auto;
  align-items: center;
  gap: 12px;
  min-width: 0;
  min-height: 52px;
  padding: 5px 0;
  color: inherit;
  border: 0;
  border-radius: 0;
  background: transparent;
  font-size: 0.875rem;
  font-weight: 500;
  text-align: start;
  overflow-wrap: anywhere;
}

.more-options button + button {
  border-top: 1px solid var(--divider);
}

.more-options button > svg {
  transform: rotate(-90deg);
}

.more-options button:enabled:hover {
  color: var(--appearance-accent);
  background: var(--hover-surface);
}

.option-name {
  display: flex;
  align-items: center;
  gap: 0.625rem;
}

.option-name svg {
  color: var(--appearance-accent);
  width: 1.05rem;
  height: 1.05rem;
}

.option-summary {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 400;
  font-variant-numeric: tabular-nums;
}

.option-summary.ready { color: var(--appearance-accent); }
.option-summary.attention { color: var(--attention); }

@media (max-height: 55rem) {
  .more-options button {
    min-height: 34px;
    padding-block: 4px;
  }
}

.mode-check, .importer-settings {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  justify-items: stretch;
  gap: 0.75rem;
}

.check-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.5rem 0.75rem;
}

.check-actions strong {
  font-size: 0.9375rem;
  font-weight: 600;
}

.check-actions .btn { margin-inline-start: auto; }
.check-actions span, .mode-record {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.mode-record {
  flex: 1 1 15rem;
  overflow-wrap: anywhere;
}

.importer-settings :deep(bdi) {
  font-family: ui-monospace, monospace;
  user-select: text;
}

.mode-picker {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
  gap: 0.625rem;
  min-inline-size: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

/* 弹窗标题和字段组名称相同，读屏仍能识别这组单选项。 */
.mode-picker :deep(legend) {
  position: absolute;
  clip-path: inset(50%);
  width: 1px;
  height: 1px;
  overflow: hidden;
}

.mode-picker :deep(label) {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  min-block-size: 3.375rem;
  padding: 0.625rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.55rem;
  font-weight: 550;
  cursor: pointer;
}

.mode-picker :deep(input) {
  margin: 0;
  color: var(--appearance-accent);
}

.mode-picker :deep(label:has(:enabled):hover) {
  border-color: var(--appearance-accent);
}

.mode-picker :deep(label:has(:checked)) {
  color: var(--appearance-accent);
  border-color: var(--appearance-accent);
  background: var(--selection);
}

.mode-picker :deep(label:has(:focus-visible)) {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}

.mode-picker :deep(label:has(:disabled)) {
  color: var(--appearance-muted);
  cursor: default;
}

.mode-picker :deep(p) {
  grid-column: 1 / -1;
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.mode-specific-panel {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.55rem;
  min-inline-size: 0;
  padding: 0.75rem 0.85rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--chrome);
}

.legacy-path {
  display: grid;
  gap: 0.2rem;
  margin: 0;
  font-size: 0.8125rem;
}

.legacy-path dt {
  color: var(--appearance-muted);
  font-weight: 600;
}

.legacy-path dd {
  margin: 0;
  overflow-wrap: anywhere;
}

.verification-disclosure {
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--chrome);
}

.verification-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.4rem 0.75rem;
  min-block-size: 2.5rem;
  padding: 0.45rem 2.25rem 0.45rem 0.75rem;
  font-size: 0.8125rem;
  font-weight: 600;
  cursor: pointer;
}

.verification-badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.35rem;
}

.verification-content {
  padding: 0.875rem;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  border-end-start-radius: calc(var(--radius-field) - 1px);
  border-end-end-radius: calc(var(--radius-field) - 1px);
}

.release-grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.75rem;
}

.release {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 0.25rem 0.5rem;
  align-items: baseline;
  margin: 0;
  padding-block-start: 0.75rem;
}

.release + .release { border-block-start: 1px solid var(--divider); }

.release dt:first-child {
  margin: 0;
  font-size: 0.8125rem;
  font-weight: 650;
}

.release dd {
  margin: 0;
}

.digest-label,
.digest {
  grid-column: 1 / -1;
  font-size: 0.78125rem;
  overflow-wrap: anywhere;
}

.digest-label {
  color: var(--appearance-muted);
}

.field-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.mode-note {
  margin: 0;
  padding: 0.5rem 0.75rem;
  border-inline-start: 3px solid var(--color-warning);
  border-radius: 0 var(--radius-field) var(--radius-field) 0;
  background: color-mix(in srgb, var(--color-warning) 7%, var(--appearance-card));
  font-size: 0.8125rem;
  line-height: 1.45;
}

.mode-note--action {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

/* 保留宿主返回的先后顺序，同列对齐状态，让具体路径单独占用下一行。 */
.check-report :deep(.check-list) {
  gap: 0;
  margin-block: 0.75rem;
  border-block: 1px solid var(--appearance-border);
}

.check-report :deep(.check-item) {
  padding: 0.625rem 0.75rem;
  border-radius: 0;
  background: transparent;
}

.check-report :deep(.check-item + .check-item) {
  border-block-start: 1px solid var(--divider);
}

.check-report :deep(.check-item[data-status="missing"]) {
  background: color-mix(in srgb, var(--color-warning) 7%, transparent);
  box-shadow: inset 3px 0 var(--color-warning);
}

.check-report :deep(.check-status) { margin-inline-start: auto; }
.check-report :deep(.check-detail) { user-select: text; }
.check-report :deep(.check-footnote) { font-size: 0.78125rem; }
.check-report:empty { display: none; }

.technical {
  font-family: ui-monospace, monospace;
}

.mode-specific-panel {
  animation: content-reveal 160ms var(--ease-enter) backwards;
}

@media (prefers-reduced-motion: reduce) {
  .mode-specific-panel {
    animation: none;
  }
}

@container (max-width: 28rem) {
  .basic-options {
    grid-auto-flow: row;
    gap: 10px;
  }

  .basic-setting:not(:only-child) {
    padding: 0;
  }
}

@container (max-width: 25rem) {
  .more-options button {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 2px 8px;
    padding-block: 8px;
  }

  .more-options button > svg {
    grid-area: 1 / 2 / 3;
  }

  .option-summary {
    padding-inline-start: 1.675rem;
  }
}
</style>
