<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import { diagnosticText, handledFailure } from '@/diagnostics/operations'
import AppIcon from '@/components/icons/AppIcon.vue'
import DownloadJobRow from '@/components/downloads/DownloadJobRow.vue'
import GameRulesSettings from './GameRulesSettings.vue'
import GameDirectoryBinding from './GameDirectoryBinding.vue'
import GameDirectoryUpdate from './GameDirectoryUpdate.vue'
import GameManagedRepair from './GameManagedRepair.vue'
import GameReleasePicker from './GameReleasePicker.vue'
import { errorText, type DownloadControl, type GameInstallStatus, type GameReleaseChoice } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import { gameMaintenanceState, showGameMaintenanceResult, startGameMaintenance } from '@/features/games/maintenance'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{
  gameId?: string, gameName?: string, status: GameInstallStatus | null, readError: string, reading: boolean,
  refresh: (id?: string) => Promise<void>,
  bindEntry?: (commit: () => Promise<unknown>) => Promise<void>, entryConflict?: boolean,
  startLauncher?: (jobId: string) => Promise<void>, launcherBusy?: boolean,
}>()
const t = useUiText(), jobs = useVersionJobsStore()
const canReadStatus = import.meta.client && Boolean(window.ssmt4Desktop?.downloads)
const canBindDirectory = import.meta.client && Boolean(window.ssmt4Desktop?.downloads?.bindGameDirectory)
const pending = ref(false), confirmId = ref('')
const keepFiles = useTemplateRef<HTMLButtonElement>('keepFiles')
const installed = computed(() => props.status?.installed)
const imported = computed(() => props.status?.imported)
const launcher = computed(() => installed.value?.entryInPrefix === true)
const launcherStatus = computed(() => installed.value?.online ? 'game.import.launcherReady' : 'game.import.launcherOffline')
const publisher = computed(() => launcher.value || installed.value?.prefixLauncher || imported.value?.prefixLauncher)
// 关联正文离线不妨碍独立安装的官方启动器使用自己的 Prefix。
const launcherJob = computed(() => launcher.value || installed.value?.prefixLauncher
  ? installed.value?.online ? installed.value.jobId : undefined
  : imported.value?.state === 'ready' && imported.value.prefixLauncher ? imported.value.jobId : undefined)
const bodyUnavailable = computed(() => imported.value && imported.value.state !== 'ready')
const importTone = computed(() => {
  const state = imported.value?.state
  if (state === 'ready') return 'badge-success'
  return state === 'accessDenied' || state === 'unknown' ? 'badge-error' : 'badge-warning'
})
// 冻结目标是计划位置；只有宿主返回成功登记后才能称为已安装目录。
const location = computed(() => installed.value ?? imported.value ?? props.status?.pendingLocation)
const job = computed(() => {
  const active = props.status?.job
  // 仅借用同一父任务的实时字节快照，不能拿同游戏另一轮安装的进度替换它。
  return jobs.active.find(row => row.kind === 'game' && 'gameId' in row && row.gameId === props.gameId && row.jobId === active?.jobId) ?? active
})
const target = computed(() => installed.value?.jobId ?? imported.value?.jobId ?? job.value?.jobId)
const maintenance = computed(() => {
  const item = props.status?.maintenance
  if (!item || (target.value && item.jobId !== target.value)) return null
  // 卸载可能已撤销登记，但它的收尾、故障或成功回执仍属于原任务号。
  return target.value || item.action === 'uninstall' ? item : null
})
const maintenanceProgress = computed(() => {
  const item = maintenance.value
  if (item?.phase !== 'running') return ''
  if (item.action === 'uninstall') return t('game.maintenance.uninstalling')
  if (item.action !== 'verify') return t('game.maintenance.applyingRules')
  return item.processedFiles
    ? t('game.maintenance.verifyingFiles', { n: item.processedFiles.toLocaleString() })
    : t('game.maintenance.verifying')
})
const maintenanceIssue = computed(() => {
  const item = maintenance.value
  return item?.phase === 'failed' || item?.phase === 'interrupted' ? item : null
})
const updating = computed(() => ['checking', 'applying'].includes(props.status?.externalUpdate?.phase ?? ''))
const maintenanceLocked = computed(() => pending.value || props.reading || updating.value || maintenance.value?.phase === 'running' ||
  (!!props.gameId && gameMaintenanceState.has(props.gameId)))
const repairPhase = computed(() => props.status?.repair?.phase)
const locked = computed(() => maintenanceLocked.value || repairPhase.value === 'checking' || repairPhase.value === 'applying')
const logs = computed(() => props.status?.containerLogs)
watch(target, () => { confirmId.value = '' })
// 破坏性确认先聚焦“取消”，不让触发卸载的回车键顺势落在确认按钮上。
watch(confirmId, id => { if (id) keepFiles.value?.focus() }, { flush: 'post' })
function reload() {
  // 已暂停的后台队列不会空转；显式刷新时同时读取进度和登记，才能看到其他窗口的继续操作。
  void jobs.refresh()
  return props.refresh(props.gameId)
}
onMounted(reload)
useFeedbackNotice(() => {
  const error = props.readError ? t(props.readError) : props.status?.error && diagnosticText(props.status, t)
  if (!error) return undefined
  return {
    type: !props.gameId ? 'warning' : !canReadStatus ? 'info' : 'error',
    title: t('game.settings.installTab'), text: error,
    action: props.gameId && canReadStatus ? {
      label: t('game.common.retry'), run: reload, disabled: () => props.reading || pending.value,
    } : undefined,
  }
})

function showMaintenanceDetails() {
  if (maintenanceIssue.value && props.gameId) {
    showGameMaintenanceResult(maintenanceIssue.value, props.gameName || props.gameId, { t })
  }
}

async function execute(action: () => Promise<unknown> | undefined) {
  const id = props.gameId
  if (!id || locked.value) return
  pending.value = true; confirmId.value = ''
  try { await action() }
  finally {
    // 即使用户已关面板，首页也要取得真实登记；不把 IPC 应答当作校验或卸载完成。
    await props.refresh(id)
    pending.value = false
  }
}

function enqueue(choice: GameReleaseChoice) {
  const id = props.gameId
  if (id && !target.value) void execute(() => jobs.enqueueGame(id, choice.channel, choice.quality))
}
function control(op: DownloadControl) {
  const id = job.value?.jobId
  if (id) void execute(() => jobs.control(op, id))
}
function maintain(action: 'verify' | 'uninstall', jobId: string) {
  const id = props.gameId, bridge = window.ssmt4Desktop?.downloads
  if (!id || !bridge || imported.value || installed.value?.jobId !== jobId) return
  if (action === 'uninstall' && confirmId.value !== jobId) return
  const fallback = action === 'verify' ? 'game.maintenance.verifyCommandFailed' : 'game.maintenance.uninstallCommandFailed'
  // 只发送游戏与登记的任务号。即使点击后目录或安装发生变化，宿主也须重新核对身份。
  void execute(async () => {
    try {
      await startGameMaintenance({ gameId: id, jobId, action, gameName: props.gameName },
        () => action === 'verify' ? bridge.verifyGame(id, jobId) : bridge.uninstallGame(id, jobId), { unavailable: fallback, t })
    } catch (cause) {
      const notice = gameErrorKey(cause) ?? errorText(cause, fallback)
      const message = handledFailure('game_maintenance', cause, { notice, gameId: id, taskId: jobId })
      showNotification('error', t(action === 'verify' ? 'game.maintenance.verify' : 'game.maintenance.uninstall'), t(message))
    }
  })
}
</script>

<template>
  <div class="install-page">
    <div class="install-toolbar">
      <div class="install-summary">
        <template v-if="reading && !status">
          <span class="loading loading-spinner loading-xs" aria-hidden="true" />
          <span class="toolbar-note" role="status">{{ t('game.install.reading') }}</span>
        </template>
        <span v-else-if="installed" class="badge badge-soft" :class="installed.online ? 'badge-success' : 'badge-warning'">
          {{ t(launcher ? launcherStatus : installed.online ? 'game.install.installed' : 'game.install.registeredOffline') }}
        </span>
        <span v-if="imported" class="badge badge-soft" :class="importTone">
          {{ t(`game.import.${imported.state}`) }}
        </span>
        <span v-else-if="!installed && job" class="badge badge-soft badge-info">
          {{ t('game.install.jobReference', { jobId: job.jobId }) }}
        </span>
        <span v-else-if="!installed && status" class="badge badge-ghost">
          {{ t('game.install.notYetInstalled') }}
        </span>
        <span v-if="reading && status" class="loading loading-spinner loading-xs" :aria-label="t('game.install.reading')" />
        <span v-if="maintenanceProgress" class="toolbar-note" role="status">
          <span class="loading loading-spinner loading-xs" aria-hidden="true" />
          {{ maintenanceProgress }}
        </span>
      </div>
      <button class="btn btn-sm" type="button" :disabled="reading || pending || !gameId" @click="reload">
        <AppIcon name="refresh" />{{ t('game.install.refreshStatus') }}
      </button>
      <button v-if="maintenanceIssue" type="button" class="btn btn-sm" @click="showMaintenanceDetails">
        {{ t('game.maintenance.viewDetails') }}
      </button>
    </div>

    <section v-if="installed" class="card card-border install-card" :class="{ 'is-offline': !installed.online }">
      <div class="card-head">
        <h3>{{ t(launcher ? launcherStatus : installed.online ? 'game.install.installed' : 'game.install.registeredOffline') }}</h3>
        <span class="badge badge-soft technical" :class="installed.online ? 'badge-success' : 'badge-warning'">#{{ installed.jobId }}</span>
      </div>
      <dl v-if="!launcher" class="install-meta">
        <div class="meta-tile">
          <dt>{{ t('game.release.channel') }}</dt>
          <dd><bdi>{{ installed.channel || t('game.release.defaultChannel') }}</bdi></dd>
        </div>
        <div class="meta-tile">
          <dt>{{ t('game.release.quality') }}</dt>
          <dd><bdi>{{ installed.quality || t('game.release.defaultQuality') }}</bdi></dd>
        </div>
        <div class="meta-tile">
          <dt>{{ t('game.release.version') }}</dt>
          <dd class="technical"><bdi>{{ installed.version }}</bdi></dd>
        </div>
      </dl>
      <div v-if="!imported" class="card-actions">
        <button type="button" class="btn btn-sm" :disabled="locked" @click="maintain('verify', installed.jobId)">
          <AppIcon name="shield" />{{ t('game.maintenance.verify') }}
        </button>
        <button type="button" class="btn btn-sm btn-ghost uninstall-btn" :disabled="locked || !!confirmId" @click="confirmId = installed.jobId">
          {{ t('game.maintenance.uninstall') }}
        </button>
      </div>
      <div v-if="!imported && confirmId === installed.jobId" class="remove-prompt" role="group" aria-labelledby="uninstall-question" aria-describedby="uninstall-target uninstall-warning">
        <strong id="uninstall-question">{{ t('game.maintenance.uninstallQuestion') }}</strong>
        <bdi id="uninstall-target" class="technical target-path">{{ installed.gameDir }}</bdi>
        <p id="uninstall-warning">{{ t('game.maintenance.uninstallWarning') }}</p>
        <div class="editor-actions">
          <button ref="keepFiles" type="button" class="btn btn-sm" @click="confirmId = ''">{{ t('game.common.cancel') }}</button>
          <button type="button" class="btn btn-error btn-sm" aria-describedby="uninstall-target uninstall-warning" :disabled="locked" @click="maintain('uninstall', confirmId)">{{ t('game.maintenance.confirmUninstall') }}</button>
        </div>
      </div>
    </section>

    <section v-else-if="job" class="card card-border install-card">
      <div class="card-head">
        <h3>{{ t('game.install.jobTitle') }}</h3>
        <span class="badge badge-soft badge-info technical">#{{ job.jobId }}</span>
      </div>
      <DownloadJobRow :key="job.jobId" :job="job" featured :pending="locked || jobs.pending.has(job.jobId)" @control="control" />
    </section>

    <section v-if="status && status.gameId === gameId && installed && (!imported || launcher)" class="card card-border install-card">
      <h3 class="card-title">{{ t('dataRecovery.gameVerify.repairTitle') }}</h3>
      <GameManagedRepair :key="`${status.gameId}:${installed.jobId}`" :status="status" :disabled="maintenanceLocked"
        :refresh="refresh" :start-launcher="startLauncher" :launcher-busy="launcherBusy" />
    </section>

    <slot v-if="imported && !locked" name="entry" />
    <GameDirectoryBinding v-if="status && (imported || (canBindDirectory && !job && (!installed || launcher)))"
      :status="status" :locked="locked" :execute="execute" :bind-entry="bindEntry" :entry-conflict="entryConflict" />

    <section v-if="publisher && (launcher || !bodyUnavailable) && repairPhase !== 'publisherOnly'" class="card card-border install-card">
      <h3 class="card-title">{{ t(bodyUnavailable ? 'game.import.launcher' : 'game.update.title') }}</h3>
      <p v-if="!bodyUnavailable" class="editor-help">{{ t('game.update.publisherHint') }}</p>
      <div class="card-actions">
        <button v-if="startLauncher && launcherJob" type="button" class="btn btn-sm" :disabled="locked || launcherBusy" @click="startLauncher(launcherJob)">
          {{ t(bodyUnavailable ? 'game.import.startLauncher' : 'game.update.openLauncher') }}
        </button>
        <p v-else>{{ t('dataRecovery.gameVerify.launcherUnavailable') }}</p>
      </div>
    </section>
    <GameDirectoryUpdate v-else-if="!publisher && status && imported" :key="`${status.gameId}:${imported.jobId}`"
      :status="status" :imported="imported" :game-name="gameName" :locked="locked" :execute="execute" />

    <section v-if="status && !installed && !job && !imported" class="card card-border install-card">
      <div class="card-head">
        <h3>{{ t('game.install.chooseRelease') }}</h3>
      </div>
      <GameReleasePicker v-if="status.options?.releases.length" :game-id="status.gameId" :options="status.options" :pending="locked" @enqueue="enqueue" />
      <p v-else-if="!status.error" class="editor-help">{{ t('game.install.noRelease') }}</p>
    </section>

    <GameRulesSettings v-if="installed && !imported && gameId" :key="gameId + installed.jobId" :game-id="gameId" :game-name="gameName"
      :job-id="installed.jobId" :locked="locked" />
    <section v-if="status" class="card card-border install-card">
      <div class="card-head">
        <h3>{{ t('game.install.locationsAndLogs') }}</h3>
      </div>
      <dl v-if="location || logs" class="path-list">
        <div v-if="location" class="path-item">
          <dt><AppIcon name="folder" />{{ t(launcher ? 'game.import.launcherWorkspace' : installed ? 'game.install.gameDirectory'
            : imported ? 'game.import.mapping' : 'game.install.plannedGameDirectory') }}</dt>
          <dd class="technical"><bdi>{{ location.gameDir }}</bdi></dd>
        </div>
        <div v-if="location" class="path-item">
          <dt><AppIcon name="box" />{{ t(installed || imported ? 'game.install.assignedPrefix' : 'game.install.plannedPrefix') }}</dt>
          <dd class="technical"><bdi>{{ location.prefix }}</bdi></dd>
        </div>
        <div v-if="logs" class="path-item">
          <dt>
            <AppIcon name="layers" />{{ t('game.install.containerLogs') }}
            <span class="badge badge-sm" :class="logs.available ? 'badge-soft badge-success' : 'badge-ghost'">
              {{ t(logs.available ? 'game.install.logsPresent' : 'game.install.logsAbsent') }}
            </span>
          </dt>
          <dd class="technical"><bdi>{{ logs.directory }}</bdi></dd>
        </div>
      </dl>
      <p v-else class="editor-help">{{ t('game.install.noLocations') }}</p>
    </section>
  </div>
</template>

<style scoped>
.install-page {
  display: grid;
  gap: 0.9rem;
  --network: var(--book-mark);
  --installed: var(--book-ink);
  --muted: var(--book-muted);
  --tile-bg: light-dark(#fffefa, #2b2c28);
  --color-info: light-dark(#0864ac, #6cb4ff);
  --color-info-content: light-dark(#fff, #06213a);
  --color-success: light-dark(#2e6b43, #87c99b);
  --color-success-content: light-dark(#fff, #0d2114);
  --color-warning: light-dark(#8e481f, #e8a674);
  --color-warning-content: light-dark(#fff, #291508);
  --color-error: light-dark(#942e23, #ffb1a7);
  --color-error-content: light-dark(#fff, #301310);
}
.install-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  padding: 0.6rem 0.85rem;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
}
.install-summary { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; min-inline-size: 0; }
.toolbar-note { color: var(--book-muted); font-size: 0.8125rem; }
.install-card {
  display: grid;
  gap: 0.85rem;
  padding: 1rem 1.15rem;
  border-color: var(--book-rule);
  background: var(--tile-bg);
}
.install-card.is-offline { border-color: color-mix(in srgb, var(--color-warning) 55%, var(--book-rule)); }
.card-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
}
h3, p, dl, dd { margin: 0; }
h3 { font: 650 1.05rem/1.4 var(--book-type); }
.install-meta {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.65rem;
}
.meta-tile, .path-item {
  display: grid;
  gap: 0.25rem;
  min-inline-size: 0;
  padding: 0.65rem 0.8rem;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
}
.meta-tile dt, .path-item dt {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4rem;
  color: var(--book-muted);
  font-size: 0.78rem;
}
.meta-tile dd { font-size: 0.92rem; font-weight: 600; overflow-wrap: anywhere; }
.path-list { display: grid; gap: 0.55rem; }
.path-item dd { font-size: 0.82rem; color: var(--book-ink); overflow-wrap: anywhere; }
.card-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  padding-top: 0.2rem;
}
.uninstall-btn { color: var(--color-error); }
.uninstall-btn:hover:not(:disabled) { background: color-mix(in srgb, var(--color-error) 14%, transparent); }
.remove-prompt {
  display: grid;
  gap: 0.55rem;
  padding: 0.85rem 0.95rem;
  border: 1px solid color-mix(in srgb, var(--color-error) 40%, var(--book-rule));
  border-inline-start: 0.25rem solid var(--color-error);
  border-radius: var(--radius-box);
  background: color-mix(in srgb, var(--color-error) 8%, var(--book-spine));
  font-size: 0.84rem;
}
.target-path { font-size: 0.8rem; color: var(--book-ink); }
.install-page :deep(.btn) { font-weight: 500; }
.install-page :deep(.btn:disabled) {
  color: var(--book-muted);
  border-color: color-mix(in srgb, var(--book-rule) 65%, transparent);
  background: color-mix(in srgb, var(--book-spine) 75%, transparent);
  opacity: 0.72;
}
.install-page :deep(.btn svg), .path-item dt svg { inline-size: 0.95rem; block-size: 0.95rem; flex: none; }
bdi { overflow-wrap: anywhere; user-select: text; }
@container (max-width: 30rem) {
  .install-meta { grid-template-columns: minmax(0, 1fr); }
}
</style>
