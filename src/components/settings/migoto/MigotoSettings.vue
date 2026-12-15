<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/input.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/menu.css'
import 'daisyui/components/select.css'
import 'daisyui/components/toggle.css'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import MigotoDialog from './MigotoDialog.vue'
import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import { migotoDependency, migotoDeployed, migotoImporterLabel, migotoTargetIssue } from '@/features/games/migoto'
import { loaderFor, defaultMode, type MigotoMode } from '@/features/games/launch'
import { firstManagerGame, managerForMode, managerModes, managerScope, modManagers, verifyMigotoSave, type ManagerScope, type ModManager } from '@/features/mods/managers'
import { workspaceLayout } from '@/features/mods/model'
import { invalidToolPaths } from '@/features/mods/toolPreview'
import type { MigotoBridge, MigotoChange, MigotoDeployment, MigotoOptions, MigotoSnapshot, RetiredDeployment } from '@/features/mods/migoto'
import AppIcon from '@/components/icons/AppIcon.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import MigotoAdvancedSection from './MigotoAdvancedSection.vue'
import MigotoDirectoriesSection from './MigotoDirectoriesSection.vue'
import MigotoModeSettings from './MigotoModeSettings.vue'
import MigotoOvertoneLibrary from './MigotoOvertoneLibrary.vue'
import MigotoPackages from './MigotoPackages.vue'
import MigotoToolSettings from './MigotoToolSettings.vue'

const GameSettingsDialog = defineAsyncComponent(() => import('@/components/games/profile/GameSettingsDialog.vue'))
const props = defineProps<{ manager?: ModManager | 'auto' }>()
const requestedManager = computed(() => props.manager === 'auto' ? undefined : props.manager)
const scope = shallowRef<ManagerScope>(new Map())
const route = useRoute()
const router = useRouter()
const t = useUiText()
const pageTitle = computed(() => t('settings.navigation.modManagement'))
const id = useId()

const bridge = import.meta.client ? window.ssmt4Desktop?.modManagement : undefined
const snapshot = shallowRef<MigotoSnapshot>()
const drafts = ref(new Map<string, MigotoOptions>())
const pickerId = ref('')
const requestAction = ref<Update['action'] | 'read'>()
const cleanup = shallowRef<{ key: string, text: string }>()
const cleanupReadFailure = ref('')
const busy = computed(() => requestAction.value !== undefined || !!cleanupReadFailure.value)
const failure = ref('')
const previews = reactive(new Map<string, { base: MigotoMode, mode: MigotoMode, force?: boolean, owner?: string }>())
const installGame = shallowRef<GameResource>()
const openingInstall = ref(false)
const retiredTarget = shallowRef<RetiredDeployment>()
type Dialog = InstanceType<typeof MigotoDialog>
const globalDialog = useTemplateRef<Dialog>('globalDialog')
const retiredDialog = useTemplateRef<Dialog>('retiredDialog')
const bridgeDialog = useTemplateRef<Dialog>('bridgeDialog')
const toolEditor = useTemplateRef<InstanceType<typeof MigotoToolSettings>>('toolEditor')
const advanced = useTemplateRef<InstanceType<typeof MigotoAdvancedSection>>('advanced')
const directories = useTemplateRef<InstanceType<typeof MigotoDirectoriesSection | typeof MigotoOvertoneLibrary>>('directories')

const saveButton = useTemplateRef<HTMLButtonElement>('saveButton')
const bridgeBox = useTemplateRef<HTMLElement>('bridgeBox')
const localFoldersDetails = useTemplateRef<HTMLDetailsElement>('localFoldersDetails')
const modeSettings = useTemplateRef<InstanceType<typeof MigotoModeSettings>>('modeSettings')

type DeploymentTarget = { importer: string, taskId: string, mode: MigotoMode }
type Update = { action: 'save', change: MigotoChange }
  | (DeploymentTarget & ({ action: 'deploy', packages: MigotoDeployment } | { action: 'undeploy' }))
  | (RetiredDeployment & { action: 'undeploy' })

useFeedbackNotice(() => {
  const issue = cleanup.value
  if (!issue) return
  const readError = cleanupReadFailure.value
  return {
    type: 'warning', title: pageTitle.value, persistent: true,
    text: readError ? `${t(issue.text)} ${t(readError)}` : t(issue.text),
    action: readError ? {
      label: t('migoto.cleanup.refresh'), run: refreshCleanupStatus, disabled: () => requestAction.value !== undefined,
    } : undefined,
  }
})

const injectionMethods = ['hook', 'direct'] as const
const maxDelay = 0x7fffffff
const maxTimeout = Math.floor(maxDelay / 1000)

// 只收窄页面可选范围。保存时保留同一个导入器的其他模式设置，回执核对仍使用完整快照。
function ownsMode(mode: MigotoMode) {
  return !props.manager || managerForMode(mode).id === currentManager.value?.id
}

// 侧栏和面板从同一份快照派生。换游戏时先按游戏 ID 定位，再判断该游戏能否显示请求的管理器。
const games = computed(() => snapshot.value?.importers ?? [])
const gameId = computed(() => {
  if (!props.manager) return games.value.find(entry => entry.id === pickerId.value)?.gameId
  const requested = route.query.game
  if (requested !== undefined) return typeof requested === 'string' ? requested : undefined
  return snapshot.value && firstManagerGame(snapshot.value, requestedManager.value)
})
const selectedGame = computed(() => games.value.find(entry => entry.gameId === gameId.value))
const importerId = computed(() => selectedGame.value?.id ?? '')
const managers = computed(() => {
  const entry = selectedGame.value
  return entry ? modManagers.filter(manager => managerModes(manager, entry).length > 0) : []
})
// 普通入口跟随已保存的加载器。指定加载器不可用时，不得借用其他面板。
const currentManager = computed(() => {
  if (!props.manager || !selectedGame.value) return
  if (requestedManager.value) return managers.value.find(item => item.id === requestedManager.value?.id)
  const saved = managerForMode(scope.value.get(selectedGame.value.gameId)?.mode)
  return managers.value.find(item => item.id === saved.id) ?? managers.value[0]
})
const retiredDeployments = computed(() => snapshot.value?.retiredDeployments?.filter(entry =>
  !props.manager || (entry.gameId === gameId.value && (!requestedManager.value || managerForMode(entry.mode).id === requestedManager.value.id))))
const importer = computed(() => {
  if (props.manager ? !currentManager.value : !snapshot.value?.enabled) return
  return selectedGame.value
})
const modes = computed(() => currentManager.value && importer.value ? managerModes(currentManager.value, importer.value) : undefined)
const { status: installStatus, reading: installReading, refresh, readError } = useGameInstallStatus(() => importer.value?.gameId)
const locked = computed(() => busy.value || modeSettings.value?.saving || openingInstall.value)
const gameDirectory = computed(() => {
  const task = importer.value?.taskId
  if (!task) return
  // 在线启动器和外部登记可共存，只显示与当前部署任务匹配的游戏本体。
  const { installed, imported } = installStatus.value ?? {}
  if (imported?.jobId === task) return imported.gameDir
  if (installed?.jobId === task) return installed.gameDir
})

async function openInstall() {
  const selected = importer.value
  if (!selected || locked.value) return
  failure.value = ''
  openingInstall.value = true
  try {
    const games = await window.ssmt4Desktop?.gameResources?.list()
    if (selected !== importer.value) return
    const game = Array.isArray(games) && games.find(item => item.id === selected.gameId)
    if (!game) throw Array.isArray(games) ? new Error('MIGOTO_GAME_RESOURCE_MISSING') : games
    installGame.value = game
  } catch (cause) {
    failure.value = handledFailure('migoto_read', cause, 'migoto.panel.installFailed')
  } finally {
    openingInstall.value = false
  }
}

async function closeInstall() {
  installGame.value = undefined
  // 安装设置也允许修改启动档案，任务和开关需要重新同步。
  await Promise.all([refresh(), update()])
  await modeSettings.value?.load()
}

const deployTargetIssue = computed(() => {
  const taskId = importer.value?.taskId
  if (!taskId) return 'migoto.deployment.noGameInstall'
  if (installReading.value) return 'game.install.reading'
  const { installed, imported } = installStatus.value ?? {}
  if ((installed ?? imported)?.jobId !== taskId) return 'game.launch.migotoUnavailable'
  return migotoTargetIssue(installed, imported, taskId)
})

function deployIssue(mode: MigotoMode) {
  return deployTargetIssue.value ?? (loaderFor(mode).protocol !== 'importer' && installStatus.value?.installed?.entryInPrefix
    ? 'migoto.deployment.directEntryRequired' : undefined)
}

const draft = computed(() => drafts.value.get(importerId.value))
// 切换面板会卸载工具编辑器。整份草稿的校验随游戏保留，避免从其他面板提交无效路径。
const invalidPaths = computed(() => {
  const entry = selectedGame.value
  return !!entry && invalidToolPaths(draft.value?.tools?.[entry.gameId])
})
const dx12Library = computed({
  get: () => draft.value?.dx12Library ?? '',
  set: (value: string) => { if (draft.value) draft.value.dx12Library = value || undefined },
})
const bridgeConfigured = computed(() => !!importer.value?.options.executable.trim())
const bridgeModified = computed(() => draft.value?.executable !== importer.value?.options.executable)
// 路径预览跟随草稿，部署检查仍以已保存的选项为准。
const bridgeFile = computed(() => {
  const path = draft.value?.executable.trim() ?? ''
  const start = path.lastIndexOf('/') + 1
  return { directory: path.slice(0, start), name: path.slice(start) }
})
const localPathsModified = computed(() => {
  const saved = importer.value?.options, current = draft.value
  return Boolean(saved && current && (['packageDirectory', 'libraryDirectory', 'dx12Library'] as const)
    .some(key => (saved[key] ?? '') !== (current[key] ?? '')))
})
const preview = computed({
  get() {
    const draft = previews.get(importerId.value)
    return draft?.owner === currentManager.value?.id ? draft : undefined
  },
  set(value) {
    // 浏览其他管理器时不能用其默认模式清空未保存的 DX 选择。
    if (value) previews.set(importerId.value, { ...value, owner: currentManager.value?.id })
    else if (previews.get(importerId.value)?.owner === currentManager.value?.id) previews.delete(importerId.value)
  },
})
const isModified = computed(() => !!(draft.value && importer.value && !sameOptions(draft.value, importer.value.options)))

const modified = computed(() => isModified.value || modeSettings.value?.canSave)

function gameSummary(entry: MigotoSnapshot['importers'][number]) {
  const current = drafts.value.get(entry.id)
  if (previews.has(entry.id) || (current && !sameOptions(current, entry.options))) return 'game.settings.unsaved'
  if (props.manager) {
    const selected = scope.value.has(entry.gameId)
      ? scope.value.get(entry.gameId)?.workspace : entry.capabilities?.[0]?.workspace
    return (selected && workspaceLayout(selected)?.renderer) || 'migoto.renderer.auto'
  }
  if (!entry.taskId) return 'migoto.workspace.uninstalledShort'
  if (entry.staleDeployments?.some(ownsMode)) return 'migoto.panel.stale'
  if (!entry.options.executable.trim()) return 'migoto.panel.bridgeMissing'
  const launch = entry.id === importerId.value && modeSettings.value?.activeLaunch
  if (launch && ownsMode(launch.migotoMode) && migotoDeployed(launch.migotoMode, entry))
    return launch.migotoEnabled ? 'migoto.panel.enabled' : 'migoto.panel.disabled'
  if ((entry.deployment && ownsMode(entry.deploymentMode ?? defaultMode)) || entry.dx12Deployments?.some(ownsMode)) return 'migoto.panel.deployed'
  return 'migoto.workspace.notDeployedShort'
}

// 历史任务按游戏合并为仅供撤销的入口，绝不据此构造可部署的导入器。
const retiredGames = computed(() => [...new Set(snapshot.value?.retiredDeployments?.map(item => item.gameId))]
  .filter(id => !games.value.some(entry => entry.gameId === id)))
const gameList = computed(() => games.value.map(entry => ({ entry, summary: gameSummary(entry) })))

function selectGame(game: string) {
  if (locked.value) return
  if (props.manager) {
    void router.push({ name: 'settings', query: { section: 'mod-management', game } })
  } else {
    pickerId.value = games.value.find(entry => entry.gameId === game)?.id ?? ''
    void update()
  }
}

const paths = computed(() => {
  if (!snapshot.value || !importer.value) return
  const base = snapshot.value.dataDir.replace(/\/$/, '')
  const taskId = importer.value.taskId
  if (!taskId) return
  const data = `${base}/3DMigoto/${taskId}`
  const game = `${base}/Game/${taskId}`
  return {
    data, importer: `${data}/Importer`, ini: `${data}/Importer/d3dx.ini`,
    game,
  }
})

// 工具设置只含以模式和字段为键的记录。重读时对象顺序可能改变，零、关闭和未设置应各自保留。
function equalFields(left: unknown, right: unknown): boolean {
  if (left === right) return true
  if (!left || !right || typeof left !== 'object' || typeof right !== 'object') return false
  const entries = Object.entries(left)
  return entries.length === Object.keys(right).length
    && entries.every(([key, value]) => Object.hasOwn(right, key) && equalFields(value, Reflect.get(right, key)))
}

function sameOptions(left: MigotoOptions, right: MigotoOptions) {
  // 文件路径为空时宿主可省略字段；其余设置仍按当前草稿中的字段比较。
  const keys = Object.keys({ ...left, ...right }) as (keyof MigotoOptions)[]
  // 只对嵌套的工具设置比较内容。重新读取快照会产生新对象，不能凭引用判断已修改。
  return keys.every(key => key === 'tools' ? equalFields(left.tools, right.tools)
    : (left[key] ?? '') === (right[key] ?? ''))
}

async function applySnapshot(reply: MigotoSnapshot, change?: MigotoChange) {
  if (props.manager) scope.value = await managerScope(reply)
  // 同一游戏的草稿可跨刷新保留；资源把导入器重绑给另一游戏时，不得带走旧草稿。
  drafts.value = new Map(reply.importers.map(entry => {
    const previous = snapshot.value?.importers.find(item => item.id === entry.id && item.gameId === entry.gameId)
    const current = previous && drafts.value.get(entry.id)
    const baseline = change && 'importer' in change && entry.id === change.importer ? change.settings : previous?.options
    return [entry.id, current && baseline && !sameOptions(current, baseline) ? current : { ...entry.options }]
  }))
  for (const key of previews.keys()) {
    const before = snapshot.value?.importers.find(item => item.id === key)
    if (!reply.importers.some(item => item.id === key && item.gameId === before?.gameId)) previews.delete(key)
  }
  snapshot.value = reply
  if (!props.manager && !games.value.some(entry => entry.id === pickerId.value)) pickerId.value = games.value[0]?.id ?? ''
}

async function refreshCleanupStatus() {
  if (!bridge || cleanup.value?.key !== 'migoto.cleanup.partial' || requestAction.value === 'read') return
  requestAction.value = 'read'
  try {
    const reply = await bridge.read()
    if ('error' in reply) throw reply
    await applySnapshot(reply)
    cleanupReadFailure.value = ''
  } catch (cause) {
    // 保留原清理诊断，只允许重读状态，不重放清理操作。
    cleanupReadFailure.value = handledFailure('migoto_read', cause, 'migoto.cleanup.statusUnavailable')
  } finally {
    requestAction.value = undefined
  }
}

function checkDeployment(reply: MigotoSnapshot, target: Exclude<Update, { action: 'save' }>) {
  const { taskId, mode } = target
  if ('gameId' in target) {
    // 资源在撤销期间重新登记时，也不能把仍存在的部署误报为已移除。
    const active = reply.importers.find(entry => entry.taskId === taskId)
    if (!reply.retiredDeployments?.some(entry => entry.taskId === taskId && entry.mode === mode)
      && (!active || !migotoDeployed(mode, active))) return
  } else {
    const row = reply.importers.find(entry => entry.id === target.importer && entry.taskId === taskId)
    if (row && migotoDeployed(mode, row) === (target.action === 'deploy')) return
  }
  throw new Error('MIGOTO_DEPLOYMENT_SCOPE_MISMATCH')
}

// 旧部署缺少有效导入器，独立入口不接受任何版本或本地路径。
function submit(bridge: MigotoBridge, request?: Update) {
  if (!request) return bridge.read()
  if (request.action === 'save') return bridge.save(request.change)
  const { taskId, mode } = request
  if ('gameId' in request) return bridge.undeployRetired(request.gameId, taskId, mode)
  if (request.action === 'deploy') return bridge.deploy(request.importer, taskId, mode, request.packages)
  return bridge.undeploy(request.importer, taskId, mode)
}

async function update(request?: Update) {
  if (!bridge || busy.value) return
  requestAction.value = request?.action ?? 'read'
  const change = request?.action === 'save' ? request.change : undefined
  const deployment = request && request.action !== 'save' ? request : undefined
  failure.value = ''
  cleanup.value = undefined
  try {
    const reply = await submit(bridge, request)
    if ('error' in reply) throw reply
    const savedImporter = change && verifyMigotoSave(reply, change)
    if (deployment) checkDeployment(reply, deployment)

    await applySnapshot(reply, change)
    const title = pageTitle.value
    if (deployment) showNotification('success', title, t(`migoto.deployment.${deployment.action}Done`))
    else if (change) showNotification('success', title, savedImporter
      ? t('migoto.actions.saved', { importer: toolEditor.value?.toolName ?? savedImporter.name }) : t('migoto.global.saved'))
    return true
  } catch (cause) {
    const fallback = deployment ? `migoto.deployment.${deployment.action}Failed` : change ? 'migoto.saveFailed' : 'migoto.readFailed'
    const key = gameErrorKey(cause)
    if (key === 'migoto.cleanup.kept' || key === 'migoto.cleanup.partial') {
      await reportCleanup(cause, deployment?.taskId)
    } else {
      failure.value = handledFailure(request ? 'migoto_save' : 'migoto_read', cause, key ?? fallback)
    }
  } finally {
    requestAction.value = undefined
  }
}

async function reportCleanup(cause: unknown, taskId?: string) {
  const key = gameErrorKey(cause)
  if (key !== 'migoto.cleanup.kept' && key !== 'migoto.cleanup.partial') return
  const text = handledFailure('migoto_save', cause, { notice: key, taskId })
  cleanup.value = { key, text }
  if (key === 'migoto.cleanup.partial') await refreshCleanupStatus()
}

function changeGlobal(event: Event) {
  if (!snapshot.value) return
  const input = event.currentTarget as HTMLInputElement
  const enabled = input.checked
  input.checked = snapshot.value.enabled
  if (enabled) void update({ action: 'save', change: { enabled } })
  else globalDialog.value?.open()
}

async function apply() {
  const selected = modeSettings.value
  if (locked.value || !selected || invalidPaths.value) return
  // 两个接口独立提交。路径写入失败或游戏已换绑时，不继续修改启动档案。
  if (isModified.value && !await saveDraft()) return
  if (selected === modeSettings.value && selected.canSave && !isModified.value) await selected.saveMode()
}

function saveDraft() {
  if (!draft.value || !importer.value || busy.value) return
  draft.value.delay = Math.min(maxDelay, Math.max(0, Math.round(Number(draft.value.delay)) || 0))
  draft.value.timeout = Math.min(maxTimeout, Math.max(1, Math.round(Number(draft.value.timeout)) || 1))
  // Electron IPC 不接受嵌套的 Vue 代理。按宿主的 JSON 契约冻结本次提交的所有字段。
  const settings: MigotoOptions = JSON.parse(JSON.stringify(draft.value))
  return update({ action: 'save', change: { importer: importer.value.id, settings } })
}

function resetDraft() {
  modeSettings.value?.reset()
  if (importer.value) drafts.value.set(importer.value.id, { ...importer.value.options })
}

function deploy(mode: MigotoMode, packages: MigotoDeployment) {
  const selected = importer.value
  if (selected?.taskId && ownsMode(mode) && !deployIssue(mode) && bridgeConfigured.value && !bridgeModified.value)
    void update({ action: 'deploy', importer: selected.id, taskId: selected.taskId, mode, packages })
}

function undeploy(mode: MigotoMode) {
  const selected = importer.value
  if (selected?.taskId && ownsMode(mode))
    void update({ action: 'undeploy', importer: selected.id, taskId: selected.taskId, mode })
}

function handleLocate(target: 'bridge' | 'save' | 'local-folders' | 'dx12-library') {
  if (target === 'save') {
    saveButton.value?.scrollIntoView?.({ block: 'center' })
    saveButton.value?.focus()
    return
  }
  if (target === 'bridge' || target === 'local-folders') bridgeDialog.value?.open()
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

// 地址栏前进、后退和侧栏选择共用刷新逻辑。同一游戏切换面板不重复读取整个清单。
watch(gameId, (next, previous) => {
  if (props.manager && previous && next) void update()
})
useInitialPageLoad(() => requestAction.value === 'read')
onMounted(() => update())
</script>

<template>
  <SettingsForm class="maintenance-settings migoto-settings" :title="pageTitle">
    <template #action>
      <div v-if="snapshot" class="workspace-switch">
        <label :for="`${id}-enabled`">{{ t('migoto.global.title') }}</label>
        <input :id="`${id}-enabled`" :checked="snapshot.enabled" :disabled="locked" type="checkbox"
          role="switch" class="toggle toggle-sm toggle-primary" :title="t('migoto.global.description')" @change="changeGlobal" />
      </div>
    </template>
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

    <SettingsPageSkeleton v-if="!snapshot && requestAction === 'read'" inline :rows="3" />

    <MigotoDialog ref="globalDialog" :title="t('migoto.panel.disableAll')" :confirm="t('migoto.panel.disableAll')"
      @confirm="update({ action: 'save', change: { enabled: false } })">
      {{ t('migoto.global.description') }} {{ t('migoto.global.disableImpact') }}
    </MigotoDialog>
    <!-- 游戏列表属于设置侧栏，操作锁和草稿仍由当前工作区维护。 -->
    <Teleport v-if="snapshot && (manager || importer)" :to="manager ? '#settings-mod-games' : 'body'" :disabled="!manager">
      <nav class="game-list" :aria-label="t('migoto.panel.games')">
        <button v-for="{ entry, summary } in gameList" :key="entry.id" type="button"
          :aria-current="entry.gameId === gameId" :disabled="locked" @click="selectGame(entry.gameId)">
          <span>{{ entry.gameName ?? t('migoto.injection.unregisteredGame', { gameId: entry.gameId }) }}</span>
          <small :class="{ dirty: summary === 'game.settings.unsaved' }">{{ t(summary) }}</small>
        </button>
        <button v-for="game in retiredGames" :key="'retired:' + game" type="button" :aria-current="game === gameId"
          :disabled="locked" @click="selectGame(game)">
          <span>{{ game }}</span>
          <small>{{ t('migoto.manager.retired') }}</small>
        </button>
      </nav>
    </Teleport>
    <div v-if="snapshot" class="manager-layout">
      <nav v-if="manager && selectedGame && managers.length" class="manager-sidebar" :aria-label="selectedGame.gameName ?? selectedGame.gameId">
        <ul class="menu">
          <li v-for="item in managers" :key="item.id">
            <NuxtLink :aria-current-value="currentManager?.id === item.id ? 'page' : 'false'" :aria-disabled="locked"
              :to="{ name: 'settings', query: { section: item.id, game: selectedGame.gameId } }"
              @click.capture="locked && $event.preventDefault()">
              {{ t(item.label) }}
            </NuxtLink>
          </li>
        </ul>
      </nav>

      <div class="manager-content">
        <p v-if="!snapshot.enabled && !importer" class="paused">{{ t('migoto.global.disabled') }} · {{ t('migoto.global.description') }}</p>

        <div v-for="retired in retiredDeployments" :key="`${retired.taskId}:${retired.mode}`" class="scope-card">
          <span>{{ t('migoto.deployment.retired', { game: retired.gameId, task: retired.taskId, mode: migotoImporterLabel(retired.mode) }) }}</span>
          <button class="btn btn-sm btn-soft btn-error" type="button" :disabled="locked" @click="retiredTarget = retired; retiredDialog?.open()">
            {{ t('migoto.deployment.undeploy') }}
          </button>
        </div>

        <MigotoDialog v-if="retiredDeployments?.length" ref="retiredDialog" :title="t('migoto.panel.remove')" :confirm="t('migoto.panel.remove')"
          @confirm="retiredTarget && update({ ...retiredTarget, action: 'undeploy' })">
          <span v-if="retiredTarget">{{ t('migoto.deployment.retired', {
            game: retiredTarget.gameId, task: retiredTarget.taskId, mode: migotoImporterLabel(retiredTarget.mode),
          }) }}</span>
        </MigotoDialog>

        <div v-if="snapshot.enabled && !importer && !retiredDeployments?.length" class="alert alert-soft alert-info" role="status">
          <span v-if="!snapshot.importers.length">{{ t('migoto.registryMissing') }}</span>
          <span v-else>{{ t(gameId && !selectedGame ? 'game.launch.migotoUnsupported' : 'migoto.manager.noGames') }}</span>
          <NuxtLink v-if="!snapshot.importers.length" class="btn btn-sm" :to="{ name: 'settings', query: { section: 'resource-check' } }">{{ t('resource.missing.openSettings') }}</NuxtLink>
        </div>

        <div v-if="importer && draft" class="game-workspace">
          <div v-if="!manager" class="game-picker">
            <label :for="`${id}-game`">{{ t('migoto.injection.importer') }}</label>
            <select :id="`${id}-game`" v-model="pickerId" class="select select-sm" :disabled="locked" @change="update()">
              <option v-for="entry in games" :key="entry.id" :value="entry.id">
                {{ entry.gameName ?? t('migoto.injection.unregisteredGame', { gameId: entry.gameId }) }}
              </option>
            </select>
          </div>
          <MigotoModeSettings
            ref="modeSettings"
            :key="`${importer.id}:${importer.gameId}:${importer.gameName ?? ''}:${importer.taskId ?? ''}:${modes?.join(',')}`"
            :modes="modes"
            :global-disabled="!snapshot.enabled"
            v-model:preview="preview"
            v-model:library="dx12Library"
            :importer="importer"
            :bridge-configured="bridgeConfigured"
            :bridge-unsaved="bridgeModified"
            :package-unsaved="draft.packageDirectory !== importer.options.packageDirectory"
            :draft-modified="isModified"
            :advanced-summary="toolEditor?.summary ?? advanced?.launchSummary ?? t(draft.arguments.trim() ? 'migoto.panel.hasArguments' : 'migoto.panel.noArguments')"
            :disabled="busy"
            @locate="handleLocate"
            @refresh="update()"
            @cleanup="reportCleanup"
          >
            <template #configuration="{ mode }">
              <div v-if="loaderFor(mode).protocol === 'importer'" class="basic-setting injection-row">
                <label :for="`${id}-injection`">{{ t('migoto.injection.method') }}</label>
                <select :id="`${id}-injection`" v-model="draft.injection" class="control" :disabled="locked">
                  <option v-for="option in injectionMethods" :key="option" :value="option">{{ t(`migoto.injection.${option}`) }}</option>
                </select>
              </div>
            </template>

            <template #environment="{ mode }">
              <section class="bridge-program" :aria-labelledby="`${id}-bridge-title`">
                <div class="bridge-heading">
                  <h3 :id="`${id}-bridge-title`">{{ t('migoto.panel.bridge') }}</h3>
                  <span class="badge badge-sm badge-soft" :class="bridgeModified || !bridgeConfigured ? 'badge-warning' : 'badge-neutral'">
                    {{ t(bridgeModified ? 'migoto.bridge.statusUnsaved' : bridgeConfigured ? 'migoto.panel.configured' : 'migoto.bridge.statusMissing') }}
                  </span>
                </div>
                <button type="button" class="btn btn-sm" :disabled="locked" aria-haspopup="dialog" @click="handleLocate('bridge')">
                  <AppIcon name="folder" class="section-icon" />
                  {{ t(bridgeFile.name ? 'migoto.panel.replace' : 'migoto.bridge.choose') }}
                </button>
                <bdi v-if="bridgeFile.name || bridgeFile.directory" dir="ltr">{{ bridgeFile.directory }}<strong>{{ bridgeFile.name }}</strong></bdi>
                <p v-if="loaderFor(mode).protocol !== 'importer'" class="field-hint">{{ t('migoto.bridge.dx12Hint') }}</p>
              </section>

              <MigotoDialog ref="bridgeDialog" editing :title="t('migoto.bridge.title')">
                <div ref="bridgeBox">
                  <div class="field-item">
                    <GamePathInput v-model="draft.executable" :label="t('migoto.bridge.executable')" />
                    <p class="field-hint">{{ t('migoto.bridge.executableHint') }}</p>
                    <p v-if="migotoDependency(mode, importer, 'projectbunny')" class="field-hint">{{ t('migoto.bridge.projectBunnyHint') }}</p>
                  </div>
                </div>

                <div v-if="manager && loaderFor(mode).protocol !== 'importer'" class="field-item">
                  <label class="field-label" :for="`${id}-bridge-args`">{{ t('migoto.bridge.arguments') }}</label>
                  <input :id="`${id}-bridge-args`" v-model="draft.arguments" class="input input-sm technical" type="text" dir="ltr" />
                </div>

                <details
                  v-if="migotoDependency(mode, importer, 'importer')"
                  ref="localFoldersDetails"
                  class="collapse collapse-arrow disclosure local-folders"
                >
                  <summary class="collapse-title local-folders__summary">
                    <span class="local-folders__title"><AppIcon name="folder" class="section-icon" />{{ t('migoto.paths.localFolders') }}</span>
                    <span v-if="localPathsModified" class="badge badge-xs badge-soft badge-warning">{{ t('game.settings.unsaved') }}</span>
                    <span v-else-if="draft.packageDirectory.trim() || (loaderFor(mode).protocol === 'importer' && draft.libraryDirectory.trim())" class="badge badge-xs badge-soft badge-info">
                      {{ t('migoto.download.localFolderReady') }}
                    </span>
                  </summary>
                  <div class="collapse-content local-folders__content">
                    <div class="paths-grid">
                      <div class="field-item">
                        <GamePathInput v-model="draft.packageDirectory" :label="t('migoto.paths.packageDirectory')" kind="directory" :described-by="`${id}-package-hint`" />
                        <p :id="`${id}-package-hint`" class="field-hint">{{ t('migoto.paths.packageDirectoryHint') }}</p>
                      </div>
                      <div v-if="loaderFor(mode).protocol === 'importer'" class="field-item">
                        <GamePathInput v-model="draft.libraryDirectory" :label="t('migoto.paths.libraryDirectory')" kind="directory" :described-by="`${id}-library-hint`" />
                        <p :id="`${id}-library-hint`" class="field-hint">{{ t('migoto.paths.libraryDirectoryHint') }}</p>
                      </div>
                    </div>
                    <p class="field-hint">{{ t('migoto.paths.installHint') }}</p>
                  </div>
                </details>
              </MigotoDialog>

              <MigotoPackages
                v-if="bridge && snapshot.enabled"
                :mode="mode"
                :bridge="bridge"
                :importer="importer"
                :request-action="requestAction"
                :game-directory="gameDirectory"
                :locked="locked"
                :bridge-configured="bridgeConfigured"
                :bridge-modified="bridgeModified"
                :local-paths-modified="loaderFor(mode).library !== 'native' && localPathsModified"
                :deploy-target-issue="deployIssue(mode)"
                allow-locate
                @install="openInstall"
                @deploy="deploy"
                @undeploy="undeploy"
                @locate="handleLocate"
              />
            </template>

            <template #directories="{ mode }">
              <MigotoOvertoneLibrary
                v-if="loaderFor(mode).library === 'native'"
                ref="directories"
                :key="`${snapshot.dataDir}:${importer.gameId}:${importer.taskId}:${mode}`"
                :mode="mode"
                :bridge="bridge" :importer="importer" :game-root="paths?.game" :disabled="busy"
              />
              <MigotoDirectoriesSection
                v-else
                ref="directories"
                :mode="mode"
                :bridge="bridge"
                :data-dir="snapshot.dataDir"
                :importer="importer"
                :paths="paths"
                :disabled="busy"
              />
            </template>

            <template #advanced="{ mode }">
              <MigotoToolSettings v-if="manager && loaderFor(mode).tool" ref="toolEditor"
                :mode="mode" :draft="draft" :importer="importer" :disabled="locked" :invalid-paths="invalidPaths" />
              <div v-else class="field-item">
                <label class="field-label" :for="`${id}-bridge-args`">{{ t('migoto.bridge.arguments') }}</label>
                <input :id="`${id}-bridge-args`" v-model="draft.arguments" class="input input-sm technical" type="text" dir="ltr" />
              </div>
              <MigotoAdvancedSection v-if="loaderFor(mode).protocol === 'importer'" ref="advanced" :draft="draft" />
            </template>
          </MigotoModeSettings>
        </div>
      </div>
    </div>

    <footer v-if="importer" class="workspace-footer">
      <NuxtLink v-if="currentManager?.modes.includes(defaultMode) && snapshot?.enabled" class="text-action" :to="{ name: 'mods', query: { game: importer.gameId, tab: 'local' } }">{{ t('migoto.renderer.mods') }}</NuxtLink>
      <button type="button" class="text-action" :disabled="locked || !directories || directories.unavailable"
        @click="directories?.openFolder()">{{ t('migoto.panel.openFolder') }}</button>
      <span role="status">{{ invalidPaths ? t('migoto.manager.invalidPaths') : modified ? t('game.settings.unsaved') : '' }}</span>
      <button type="button" class="btn btn-sm" :disabled="locked || !modified" @click="resetDraft">{{ t('migoto.actions.reset') }}</button>
      <button ref="saveButton" type="button" class="btn btn-sm btn-primary" :disabled="locked || !modified || invalidPaths" @click="apply">
        {{ t('migoto.actions.save') }}
      </button>
    </footer>

    <GameSettingsDialog v-if="installGame" :game="installGame" initial-section="install" :status="installStatus"
      :reading="installReading" :read-error="readError" :refresh="refresh" @closed="closeInstall" />
  </SettingsForm>
</template>

<style scoped>
.migoto-settings {
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
  --site-accent: var(--appearance-accent);
  --focus: var(--appearance-accent);
  --appearance-accent: light-dark(#16644c, #98d7bc);
  --appearance-border: light-dark(#dde2df, #333638);
  --appearance-muted: light-dark(#59645f, #b3bab7);
  --color-primary: var(--appearance-accent);
  --color-primary-content: light-dark(#fff, #102e23);
  --chrome: light-dark(#f8f9f8, #17191b);
  --divider: light-dark(#e9ecea, #2b2e30);
  --hover-surface: light-dark(#eff2f0, #25292a);
  --selection: light-dark(#e1ece6, #283730);
  --attention: light-dark(#925006, #efb880);
  --option-gap: clamp(14px, 2.6cqi, 28px);
  gap: 0;
  padding: 0;
  background: var(--appearance-card);
  border-color: var(--appearance-border);
  overflow: clip;
}

.migoto-settings > :deep(header), .workspace-footer {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 10px clamp(14px, 3cqi, 24px);
  min-height: 60px;
  background: var(--chrome);
}

.migoto-settings :deep(#settings-page-heading) {
  font-size: 1.1875rem;
  font-weight: 650;
}

.migoto-settings :deep(.workspace-switch) {
  display: inline-flex;
  align-items: center;
  gap: 12px;
  font-weight: 500;
  font-size: 0.875rem;
}

.migoto-settings :deep(.text-action) {
  color: var(--appearance-accent);
  font-weight: 500;
  font-size: 0.8125rem;
  min-height: 31px;
  background: none;
  border: 0;
  padding: 0;
}

.migoto-settings :deep(.text-action:hover:enabled) {
  text-decoration: underline;
  text-underline-offset: 4px;
}

.migoto-settings :deep(.text-action:disabled) {
  color: var(--appearance-muted);
  opacity: 0.65;
}

.migoto-settings :deep(.btn) {
  border-radius: 6px;
  box-shadow: none;
  background-image: none;
  text-shadow: none;
}

.manager-layout {
  display: flex;
  flex: 1;
}

.manager-sidebar {
  flex: 0 0 clamp(7rem, 24cqi, 12rem);
  min-width: 0;
  background: var(--chrome);
  border-inline-end: 1px solid var(--appearance-border);
}

.manager-sidebar .menu {
  position: sticky;
  top: 0;
  width: 100%;
  margin: 0;
  padding: 12px clamp(4px, 1cqi, 10px);
  gap: 4px;
}

.manager-sidebar a {
  display: flex;
  min-height: 40px;
  padding: 8px clamp(6px, 1.2cqi, 12px);
  border-radius: 6px;
  font-size: clamp(0.8125rem, 2cqi, 0.875rem);
  word-break: keep-all;
  color: var(--appearance-muted);
  text-decoration: none;
  overflow-wrap: anywhere;
}

.manager-sidebar a:hover {
  background: var(--hover-surface);
}

.manager-sidebar a[aria-current="page"] {
  background: var(--selection);
  color: var(--appearance-accent);
  font-weight: 600;
}

.manager-content {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-width: 0;
}

/* 此列表挂载在设置侧栏，沿用侧栏主题和滚动区域。 */
.game-list {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  margin: 4px 0 0 10px;
  gap: 2px;
  border-inline-start: 1px solid var(--surface-border);
  padding-inline-start: 4px;
}

.game-list button {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px 8px;
  flex-wrap: wrap;
  text-align: start;
  min-height: 36px;
  padding: 6px 9px;
  color: var(--muted);
  background: transparent;
  border: 0;
  border-radius: 6px;
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.game-list small {
  color: var(--muted);
  font-size: 0.6875rem;
  font-weight: 400;
}

.game-list .dirty {
  color: light-dark(#925006, #efb880);
}

.game-list button:hover {
  background: var(--hover);
}

.game-list button[aria-current="true"] {
  background: var(--selected);
  color: var(--focus);
  font-weight: 600;
}

.game-workspace {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  flex: 1;
  align-items: start;
}

.game-picker {
  display: none;
}

.game-workspace :deep(.unified-workspace) {
  --section-gap: clamp(10px, 8dvh - 48px, 36px);
  container-type: inline-size;
  min-width: 0;
  align-self: stretch;
  padding: var(--section-gap) clamp(18px, 3.4cqi, 38px) 12px;
}

.game-workspace :deep(.basic-setting) {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 34px;
  font-size: 0.8125rem;
  color: var(--appearance-muted);
}

.game-workspace :deep(.control) {
  width: clamp(136px, 18cqi, 186px);
  max-width: 72%;
  min-width: 0;
  min-height: 32px;
  padding: 5px 8px;
  font-size: 0.8125rem;
  color: var(--text);
  background: light-dark(#fff, #25282a);
  border: 1px solid light-dark(#cdd4d0, #414547);
  border-radius: 6px;
  appearance: auto;
}

.game-workspace :deep(.control:hover) {
  border-color: var(--appearance-muted);
}

.game-workspace :deep(.mode-button) {
  width: 13rem;
}

.injection-row {
  padding-inline-start: var(--option-gap);
  border-inline-start: 1px solid var(--appearance-border);
}

.workspace-footer {
  position: sticky;
  bottom: 0;
  z-index: 1;
  border-top: 1px solid var(--appearance-border);
  justify-content: end;
}

.workspace-footer a.text-action {
  display: inline-flex;
  align-items: center;
}

.workspace-footer span {
  margin-inline-start: auto;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.workspace-footer .btn {
  min-width: 83px;
  min-height: 34px;
}

.paused, .scope-card {
  padding: 1.25rem;
  color: var(--appearance-muted);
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
  background: var(--selection);
  color: var(--appearance-muted);
  border-color: transparent;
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

.section-icon {
  inline-size: 1rem;
  block-size: 1rem;
  flex-shrink: 0;
  color: var(--appearance-muted);
}

.bridge-program {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: center;
  gap: 0.375rem 0.75rem;
  margin-top: var(--section-gap, 23px);
  padding: 0.75rem 1rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.5rem;
  background: var(--appearance-card);
}

.bridge-heading {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem 0.625rem;
}

.bridge-heading h3 {
  margin: 0;
  font-size: 1rem;
  font-weight: 600;
}

.bridge-program bdi, .bridge-program .field-hint {
  grid-column: 1 / -1;
  margin: 0;
  color: var(--appearance-muted);
}

.bridge-program bdi {
  font: 0.8125rem/1.5 ui-monospace, monospace;
  white-space: break-spaces;
  overflow-wrap: anywhere;
  user-select: text;
}

.bridge-program strong {
  display: inline-block;
  max-inline-size: 100%;
  vertical-align: top;
  color: var(--text);
}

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

/* 短窗口为组件表和页脚留出空间，四个管理页仍使用相同的操作区域。 */
@media (max-height: 50rem) {
  .migoto-settings > :deep(header), .workspace-footer {
    min-height: 52px;
    padding-block: 7px;
  }

  .game-workspace :deep(.unified-workspace) {
    --section-gap: 8px;
  }
}

@container (max-width: 28rem) {
  .injection-row {
    border: none;
    padding: 0;
  }
}

@container (max-width: 40rem) {
  .migoto-settings > :deep(header), .workspace-footer {
    min-height: 52px;
    padding-block: 7px;
  }

  .paths-grid {
    grid-template-columns: minmax(0, 1fr);
  }

  .game-workspace :deep(.unified-workspace) {
    --section-gap: clamp(10px, 7dvh - 49px, 28px);
  }

  .game-picker {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 18px;
    border-bottom: 1px solid var(--appearance-border);
  }

  .game-picker .select {
    min-width: 0;
    width: 65%;
  }
}
</style>
