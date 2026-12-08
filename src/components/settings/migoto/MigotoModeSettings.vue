<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import GamePathInput from '@/components/games/GamePathInput.vue'
import MigotoCheckReport from '@/components/games/MigotoCheckReport.vue'
import MigotoModePicker from '@/components/games/MigotoModePicker.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { configPublicationNotice, configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import type { MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable, migotoImporterLabel, patchMigotoLaunch } from '@/features/games/migoto'
import { parseProfile, profileDefaults, readDesktopProfile, readDesktopProfileRecord, type GameProfile } from '@/features/games/profile'
import { reshadeAddonSource, type MigotoSnapshot } from '@/features/mods/migoto'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{
  importer: MigotoSnapshot['importers'][number]
  bridgeConfigured: boolean
  bridgeUnsaved: boolean
  packageUnsaved: boolean
  draftModified: boolean
  disabled: boolean
}>()
const emit = defineEmits<{ locate: [target: 'save'] }>()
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
// 登记游戏先确认档案中的模式，避免资源包先按默认 DX11 请求。
const mode = ref<MigotoMode | undefined>(canReadProfile ? undefined : defaults.launch.migotoMode)
const loading = ref(false), saving = ref(false), loadFailure = ref('')
const dx12LibraryBox = useTemplateRef<HTMLElement>('dx12LibraryBox')

let active = true
onScopeDispose(() => { active = false })

const native = computed(() => profile.value?.runtime.mode === 'native')
const modeUnavailable = computed(() => !mode.value || !isMigotoModeAvailable(mode.value, props.importer))
const dx12 = computed(() => !modeUnavailable.value && (mode.value === 'dx12' || mode.value === 'zzmidx12') ? props.importer.dx12 : undefined)
const adapter = computed(() => mode.value === 'zzmidx12' ? dx12.value?.adapter : undefined)
const original = computed(() => mode.value === 'wwmi-dx12' ? props.importer.wwmiDx12 : undefined)
const deployed = computed(() => {
  if (!mode.value) return false
  return mode.value === 'dx11' ? Boolean(props.importer.deployment) : Boolean(props.importer.dx12Deployments?.includes(mode.value))
})
const browsingDifferentMode = computed(() => Boolean(profile.value && mode.value && mode.value !== profile.value.launch.migotoMode))

const wwmiPackageUnsaved = computed(() => !!original.value && !props.importer.dx12Deployments?.includes('wwmi-dx12') && props.packageUnsaved)
const pathsUnsaved = computed(() => props.bridgeUnsaved || wwmiPackageUnsaved.value
  || (!!dx12.value && !dx12.value.package && library.value !== (props.importer.options.dx12Library ?? '')))

const { result, failure, pending, needsRecheck, check, available } = useMigotoCheck(() => {
  const saved = profile.value, selected = mode.value
  // 检测读取已保存的 Bridge 和运行库，未保存的路径不能沿用旧检测结果。
  if (!saved || !selected || pathsUnsaved.value || modeUnavailable.value) return
  const { importer } = props
  const pinned = original.value
  // 只让当前原版和受管 ReShade 的收据废弃这份报告；其他模式、旧清单和无关任务不受影响。
  const publications = jobs.migotoPublications
  const publication = pinned?.reshade && ((publications[`${pinned.package}:${pinned.version}`] ?? 0)
    + (publications[`${reshadeAddonSource}:${pinned.reshade.version}`] ?? 0))
  return { gameId: importer.gameId, importer, publication, profile: { ...saved, launch: { ...saved.launch, migotoMode: selected } } }
})

const busy = computed(() => props.disabled || saving.value)
const canSave = computed(() => !busy.value && !!profile.value && !profile.value.launch.migotoEnabled
  && !native.value && !modeUnavailable.value && mode.value !== profile.value.launch.migotoMode)

const gameSwitchSummary = computed(() => {
  if (native.value) return { label: t('migoto.workspace.gameSwitchNative'), badge: 'badge-ghost' }
  if (!profile.value) return { label: t('migoto.workspace.gameSwitchUnknown'), badge: 'badge-ghost' }
  if (profile.value.launch.migotoEnabled) return { label: t('migoto.workspace.gameSwitchOn'), badge: 'badge-soft badge-success' }
  return { label: t('migoto.workspace.gameSwitchOff'), badge: 'badge-ghost' }
})

const deploySummary = computed(() => {
  if (!props.importer.taskId) return { label: t('migoto.workspace.uninstalledShort'), badge: 'badge-ghost' }
  if (deployed.value) return { label: t('migoto.workspace.deployedShort', { task: props.importer.taskId }), badge: 'badge-soft badge-success' }
  return { label: t('migoto.workspace.notDeployedShort'), badge: 'badge-soft badge-warning' }
})

const nextStepMessage = computed(() => {
  if (modeUnavailable.value) return t(deployed.value ? 'migoto.workspace.nextUnavailableDeployed' : 'migoto.workspace.nextUnavailable')
  if (browsingDifferentMode.value && canSave.value) return t('migoto.workspace.nextSaveMode')
  if (!props.importer.taskId) return t('migoto.workspace.nextInstallGame')
  if (!props.bridgeConfigured || props.bridgeUnsaved) return t('migoto.workspace.nextConfigureBridge')
  if (pathsUnsaved.value || props.draftModified) return t('migoto.workspace.nextSaveDraft')
  if (!deployed.value) return t('migoto.workspace.nextDeploy')
  if (needsRecheck.value) return t('migoto.workspace.nextRecheck')
  if (profile.value && !profile.value.launch.migotoEnabled) return t('migoto.workspace.nextEnableInGame')
  if (result.value?.ready) return t('migoto.workspace.nextReady')
  if (result.value && !result.value.ready) return t('migoto.workspace.nextCheckIssues')
  return t('migoto.workspace.nextCheckDependencies')
})

function focusLibrary() {
  dx12LibraryBox.value?.scrollIntoView?.({ block: 'center' })
  dx12LibraryBox.value?.querySelector<HTMLInputElement>('input')?.focus()
}

defineExpose({ focusLibrary })

async function load() {
  if (!canReadProfile || loading.value) return
  loading.value = true
  loadFailure.value = ''
  try {
    const stored = await readDesktopProfile(gameId, defaults) ?? defaults
    // 游戏选择改变会卸载此卡；旧档案回执不能恢复工作区。
    if (!active) return
    profile.value = stored
    mode.value = stored.launch.migotoMode
  } catch (cause) {
    if (active) loadFailure.value = handledFailure('profile_read', cause, { notice: 'game.profile.readFailed', gameId })
  } finally {
    if (active) loading.value = false
  }
}

async function saveMode() {
  const checked = profile.value, nextMode = mode.value
  if (!bridge || !checked || !nextMode || !canSave.value) return
  saving.value = true
  try {
    // 从原始档案提交局部变更，保留其他设置及检测后更新的游戏资料。
    const record = await readDesktopProfileRecord(gameId)
    if (!active) return
    const latest = record ? parseProfile(JSON.stringify(record), defaults) : defaults
    if (latest.runtime.mode === 'native' || latest.launch.migotoEnabled || latest.launch.migotoMode !== checked.launch.migotoMode
      || !isMigotoModeAvailable(nextMode, props.importer)) {
      profile.value = latest
      mode.value = latest.launch.migotoMode
      showNotification('warning', t('migoto.mode.title'), t('migoto.check.profileChanged'))
      return
    }
    const patch = { migotoMode: nextMode }
    const reply = await bridge.save(gameId, JSON.stringify(patchMigotoLaunch(record ?? defaults, patch)))
    const published = configPublicationNotice(reply)
    if ('error' in reply && !published) throw reply
    if (!active) return
    profile.value = { ...latest, launch: { ...latest.launch, ...patch } }
    if (published) showNotification('warning', t('migoto.mode.title'), t(handledFailure('profile_save', reply, { notice: published, gameId })))
    else showNotification('success', t('migoto.mode.title'), t('migoto.mode.saved'))
  } catch (cause) {
    if (active) showNotification('error', t('migoto.mode.title'), t(handledFailure('profile_save', cause, {
      notice: configReadOnlyNotice(cause) ?? 'game.profile.desktopSaveFailed', gameId,
    })))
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
    <section class="workspace-overview" :aria-label="t('migoto.workspace.modeSummary')">
      <div class="overview-cell">
        <span class="overview-label">{{ t('migoto.workspace.gameSwitch') }}</span>
        <div class="overview-value">
          <span class="badge badge-sm" :class="gameSwitchSummary.badge">{{ gameSwitchSummary.label }}</span>
        </div>
      </div>

      <div class="overview-cell">
        <span class="overview-label">{{ t('migoto.workspace.modeSummary') }}</span>
        <div class="overview-value">
          <strong class="overview-mode"><bdi>{{ migotoImporterLabel(mode, importer) }}</bdi></strong>
          <span v-if="browsingDifferentMode" class="badge badge-xs badge-soft badge-warning">{{ t('migoto.workspace.browsingTag') }}</span>
          <span v-else-if="profile" class="badge badge-xs badge-soft badge-info">{{ t('migoto.workspace.savedTag') }}</span>
        </div>
      </div>

      <div class="overview-cell">
        <span class="overview-label">{{ t('migoto.workspace.deploySummary') }}</span>
        <div class="overview-value">
          <span class="badge badge-sm" :class="deploySummary.badge">{{ deploySummary.label }}</span>
        </div>
      </div>

      <div class="overview-cell overview-cell--guide">
        <span class="overview-label">{{ t('migoto.workspace.nextStep') }}</span>
        <p class="overview-guide">{{ nextStepMessage }}</p>
      </div>
    </section>

    <section class="workspace-section importer-settings" :aria-labelledby="`${id}-heading`">
      <header class="section-head">
        <div class="section-head__title">
          <AppIcon name="layers" class="section-icon" />
          <h3 :id="`${id}-heading`" class="section-title">{{ t('migoto.mode.management') }}</h3>
        </div>
        <div v-if="profile" class="card-actions mode-record">
          <span class="badge badge-sm badge-soft badge-info saved-mode">
            {{ t('migoto.mode.savedMode', { mode: migotoImporterLabel(profile.launch.migotoMode, importer) }) }}
          </span>
          <button
            type="button"
            class="btn btn-sm"
            :class="{ 'btn-primary': canSave }"
            :disabled="!canSave"
            @click="saveMode"
          >
            {{ t('migoto.mode.save') }}
          </button>
        </div>
      </header>

      <p v-if="browsingDifferentMode && profile" class="browsing-banner" role="status">
        {{ t('migoto.workspace.browsingDiffHint', {
          browsing: migotoImporterLabel(mode, importer),
          saved: migotoImporterLabel(profile.launch.migotoMode, importer),
        }) }}
      </p>

      <MigotoModePicker v-model="mode" class="mode-picker" :importer="importer" :disabled="busy" selected-hints inspect-deployments />

      <p v-if="native" class="field-hint">{{ t('migoto.mode.nativeHint') }}</p>
      <p v-else-if="profile?.launch.migotoEnabled" class="field-hint">{{ t('migoto.mode.changeHint') }}</p>
      <p v-else-if="!canReadProfile" class="field-hint">{{ t('migoto.mode.profileUnavailable') }}</p>
      <p v-if="importer.vulkan?.importer === 'efmi-vulkan'" class="mode-note">{{ t('migoto.mode.efmiUnavailable', { version: importer.vulkan.version }) }}</p>

      <div v-if="mode === 'dx11'" class="mode-specific-panel">
        <slot name="configuration" :mode="mode" />
        <p class="field-hint">{{ t('migoto.mode.dx11Settings') }}</p>
      </div>

      <div v-if="original" class="mode-specific-panel">
        <p class="field-hint">{{ t(original.reshade ? 'migoto.mode.wwmiDx12ManagedPackageHint' : 'migoto.mode.wwmiDx12PackageHint') }}</p>
      </div>

      <div v-if="dx12" ref="dx12LibraryBox" class="mode-specific-panel">
        <template v-if="dx12.package === 'projectbunny'">
          <p class="field-hint">{{ t('migoto.mode.managedLibraryHint') }}</p>
          <dl v-if="importer.options.dx12Library" class="legacy-path">
            <dt>{{ t('migoto.mode.legacyLibrary') }}</dt>
            <dd><bdi dir="ltr">{{ importer.options.dx12Library }}</bdi></dd>
          </dl>
        </template>
        <template v-else>
          <GamePathInput v-model="library" :label="t('migoto.mode.dx12Library')" kind="file" :described-by="`${id}-library-hint`" />
          <p :id="`${id}-library-hint`" class="field-hint">{{ t('migoto.mode.dx12LibraryHint') }}</p>
        </template>
        <p v-if="adapter" class="field-hint">{{ t('migoto.mode.zzmidx12PackageHint') }}</p>
      </div>

      <details v-if="dx12 || original" class="collapse collapse-arrow disclosure verification-disclosure">
        <summary class="collapse-title verification-summary">
          <span>{{ t('migoto.mode.verificationDetails') }}</span>
          <span class="verification-badges">
            <span v-if="dx12" class="badge badge-xs badge-ghost technical"><bdi dir="ltr">{{ dx12.version }}</bdi></span>
            <span v-if="adapter" class="badge badge-xs badge-ghost technical"><bdi dir="ltr">{{ adapter.version }}</bdi></span>
            <span v-if="original" class="badge badge-xs badge-ghost technical"><bdi dir="ltr">{{ original.version }}</bdi></span>
          </span>
        </summary>
        <div class="collapse-content verification-content">
          <div class="release-grid">
            <dl v-if="dx12" class="release">
              <dt>{{ t('migoto.mode.dx12Release') }}</dt>
              <dd class="badge badge-sm badge-ghost"><bdi dir="ltr">{{ dx12.version }}</bdi></dd>
              <dt class="digest-label">{{ adapter ? t('migoto.mode.dx12LibraryDigest') : 'SHA-256' }}</dt>
              <dd class="digest"><bdi dir="ltr">{{ dx12.sha256 }}</bdi></dd>
            </dl>
            <dl v-if="adapter" class="release">
              <dt>{{ t('migoto.mode.zzmidx12Release') }}</dt>
              <dd class="badge badge-sm badge-ghost"><bdi dir="ltr">{{ adapter.version }}</bdi></dd>
              <dt class="digest-label">{{ t('migoto.mode.zzmidx12ConfigDigest') }}</dt>
              <dd class="digest"><bdi dir="ltr">{{ adapter.sha256 }}</bdi></dd>
            </dl>
            <dl v-if="original" class="release">
              <dt>{{ t('migoto.mode.wwmiDx12Release') }}</dt>
              <dd class="badge badge-sm badge-ghost"><bdi dir="ltr">{{ original.version }}</bdi></dd>
              <dt class="digest-label">SHA-256</dt>
              <dd class="digest"><bdi dir="ltr">{{ original.sha256 }}</bdi></dd>
            </dl>
          </div>
        </div>
      </details>
    </section>

    <slot name="environment" :mode="mode" />

    <section v-if="profile || !available || pathsUnsaved" class="workspace-section mode-check" :aria-labelledby="`${id}-check-heading`">
      <header class="section-head">
        <div class="section-head__title">
          <AppIcon name="shield" class="section-icon" />
          <h4 :id="`${id}-check-heading`" class="section-title">{{ t('settings.dependencies.title') }}</h4>
        </div>
        <button
          v-if="profile"
          type="button"
          class="btn btn-sm"
          :disabled="!available || busy || pending || pathsUnsaved || modeUnavailable"
          @click="check"
        >
          <AppIcon name="refresh" aria-hidden="true" />{{ t('migoto.check.recheck') }}
        </button>
      </header>

      <p v-if="needsRecheck" class="mode-note" role="status">{{ t('migoto.check.componentPublished') }}</p>

      <div v-if="pathsUnsaved" class="mode-note mode-note--action">
        <span>{{ t(wwmiPackageUnsaved ? 'migoto.check.saveWwmiPackageFirst' : 'migoto.check.saveLibraryFirst') }}</span>
        <button type="button" class="btn btn-xs" @click="emit('locate', 'save')">
          {{ t('migoto.deployment.goSaveDraft') }}
        </button>
      </div>

      <MigotoCheckReport class="check-report" :available="available" :result="result" :failure="failure" :pending="pending" />
    </section>

    <slot name="directories" :mode="mode" />
    <slot name="advanced" :mode="mode" />
  </div>
</template>

<style scoped>
.loading-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.unified-workspace {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.875rem;
  min-inline-size: 0;
}

.workspace-overview {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr)) minmax(15rem, 1.45fr);
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
  overflow: hidden;
}

.overview-cell {
  display: grid;
  gap: 0.3rem;
  align-content: start;
  min-inline-size: 0;
  padding: 0.75rem 0.9rem;
  border-inline-end: 1px solid var(--appearance-border);
}

.overview-cell:last-child {
  border-inline-end: 0;
}

.overview-label {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
}

.overview-value {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4rem;
  min-inline-size: 0;
}

.overview-mode {
  font-size: 0.875rem;
  font-weight: 650;
  overflow-wrap: anywhere;
}

.overview-guide {
  margin: 0;
  font-size: 0.8125rem;
  line-height: 1.45;
  color: var(--text);
  overflow-wrap: anywhere;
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
  overflow-wrap: anywhere;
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

.importer-settings :deep(bdi) {
  font-family: ui-monospace, monospace;
}

.mode-record {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  min-inline-size: 0;
}

.saved-mode {
  max-inline-size: 100%;
  block-size: auto;
  min-block-size: 1.5rem;
  white-space: normal;
}

.browsing-banner {
  margin: 0;
  padding: 0.5rem 0.75rem;
  border: 1px solid color-mix(in srgb, var(--color-info) 34%, var(--appearance-border));
  border-radius: var(--radius-field);
  background: color-mix(in srgb, var(--color-info) 8%, var(--appearance-card));
  font-size: 0.8125rem;
  line-height: 1.45;
}

.mode-picker {
  display: flex;
  flex-wrap: wrap;
  gap: 0.4rem;
  min-inline-size: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

.mode-picker :deep(legend) {
  padding: 0 0 0.35rem;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 600;
}

.mode-picker :deep(label) {
  display: flex;
  flex: 1 1 9.5rem;
  align-items: center;
  gap: 0.5rem;
  min-block-size: 2.4rem;
  padding: 0.35rem 0.65rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  cursor: pointer;
}

.mode-picker :deep(label:has(:enabled):hover) {
  background: var(--hover);
}

.mode-picker :deep(label:has(:checked)) {
  border-color: var(--appearance-accent);
  background: color-mix(in srgb, var(--appearance-accent) 10%, var(--appearance-card));
  font-weight: 600;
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
  flex-basis: 100%;
  margin: 0.15rem 0 0;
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
  background: var(--color-base-200);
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
  background: var(--color-base-200);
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
  padding: 0.75rem;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  border-end-start-radius: calc(var(--radius-field) - 1px);
  border-end-end-radius: calc(var(--radius-field) - 1px);
}

.release-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 16.5rem), 1fr));
  gap: 0.625rem;
  min-inline-size: 0;
}

.release {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 0.3rem 0.5rem;
  align-items: baseline;
  margin: 0;
  padding: 0.65rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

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

.check-report :deep(ul) {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 16.5rem), 1fr));
  gap: 0.5rem;
}

.check-report:empty {
  display: none;
}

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

@container (max-width: 54rem) {
  .workspace-overview {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .overview-cell {
    border-block-end: 1px solid var(--appearance-border);
  }

  .overview-cell:nth-child(even) {
    border-inline-end: 0;
  }

  .overview-cell:nth-last-child(-n + 2) {
    border-block-end: 0;
  }
}

@container (max-width: 30rem) {
  .workspace-overview {
    grid-template-columns: minmax(0, 1fr);
  }

  .overview-cell {
    border-inline-end: 0;
    border-block-end: 1px solid var(--appearance-border);
  }

  .overview-cell:last-child {
    border-block-end: 0;
  }

  .mode-picker :deep(label) {
    flex-basis: 100%;
  }
}
</style>
