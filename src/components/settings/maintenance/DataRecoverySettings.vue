<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { shouldRetryResourceCheck, useRecoveryCheck } from '@/composables/settings/useRecoveryCheck'
import type { IpcFailure, MetadataAction, MetadataHistoryPage, MetadataItem, MetadataSelection, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import type { MetadataSafeRepairResult } from '@/desktop/metadata'
import { usePreferencesStore } from '@/stores/preferences'
import { isResourceBusy } from '@/shared/metadata-status'
import PortableSettings from './PortableSettings.vue'
import SafeRepairReceipt from './SafeRepairReceipt.vue'
import RecoveryAdvancedDiagnostics from './recovery/RecoveryAdvancedDiagnostics.vue'
import RecoveryBrowserSources from './recovery/RecoveryBrowserSources.vue'
import RecoveryConfirmDialog, { type RecoveryConfirmationMode } from './recovery/RecoveryConfirmDialog.vue'
import RecoveryExceptionCenter from './recovery/RecoveryExceptionCenter.vue'
import RecoveryHealthOverview from './recovery/RecoveryHealthOverview.vue'
import RecoveryHistorySection from './recovery/RecoveryHistorySection.vue'
import RecoveryProtectedItems from './recovery/RecoveryProtectedItems.vue'
import RecoveryRebuildSection from './recovery/RecoveryRebuildSection.vue'
import { browserSourceDigest, isBrowserSourceWaiting } from './recoveryBrowserSource'
import {
  browserCheckReceipt,
  type BrowserCheckReceipt,
  buildDefaultExpansion,
  buildRecoveryGroups,
  collectAttentionEntries,
  normalizeRecoveryKind,
  resolveGroupId,
  summarizeRecoveryHealth,
  type RecoveryGroup,
} from './recoveryGroups'

const t = useUiText()
const preferences = usePreferencesStore()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const bridge = desktop?.metadata
const temporaryProfile = Boolean(desktop?.recovery)
const databaseUnavailable = desktop?.databaseReady === false
const { check, cancelCheck, checking, manualChecking, cancelState, unverified, retained, observe } = useRecoveryCheck(bridge)

type Operation = Exclude<RecoveryConfirmationMode, 'fullBackup'> | 'status' | 'check' | 'browserOffline' | 'browserSource' | 'gameEvidence' | 'cancel' | 'history'
type Action = MetadataAction
const directions = ['restore', 'accept'] as const
const passiveStates = ['consistent', 'archived', 'runtime-pending', 'excluded']
const stateTones: Record<string, [string, string]> = {
  consistent: ['badge-success', 'status-success'],
  changed: ['badge-warning', 'status-warning'],
  added: ['badge-warning', 'status-warning'],
  missing: ['badge-error', 'status-error'],
  corrupted: ['badge-error', 'status-error'],
  unavailable: ['badge-error', 'status-error'],
  archived: ['badge-ghost', 'status-neutral'],
  'runtime-pending': ['badge-info', 'status-info'],
}

const report = shallowRef<MetadataStatus>()
const safeRepairResult = shallowRef<MetadataSafeRepairResult>()
const offlineReceipt = shallowRef<BrowserCheckReceipt>()
const browserSourceResults = shallowReactive(new Map<string, BrowserCheckReceipt>())
const latestBrowserSource = ref<string>()
const repairedGame = ref<string>()
const busy = ref<Operation>()
const occupied = computed(() => !!busy.value || checking.value)
const failure = shallowRef<{ key: string, operationId?: string, completed?: string }>()
const refreshRequired = ref(false)
const needsRefresh = computed(() => refreshRequired.value || !!unverified.value)
const selected = reactive(new Map<string, Action>())
const rebuildSelected = reactive(new Set<string>())
const profileSelected = reactive(new Set<string>())
const expandedGroups = reactive<Record<string, boolean>>({})
const expandedClusters = reactive<Record<string, boolean>>({})
const confirmation = ref<RecoveryConfirmationMode>()
const confirmDialog = useTemplateRef<InstanceType<typeof RecoveryConfirmDialog>>('confirmDialog')

const historyOpen = ref(false)
const history = shallowRef<MetadataHistoryPage>()
const historyIndex = ref(0)
const cursors: (string | undefined)[] = [undefined]

const inventory = computed(() => buildRecoveryGroups(report.value?.items ?? []))
const groups = computed(() => inventory.value.groups)
const showBrowserSourceCheck = computed(() => !temporaryProfile && !!bridge?.checkBrowserSource && !report.value?.browserProfileRebuild)
const canCheckBrowserSource = computed(() => showBrowserSourceCheck.value && !!report.value?.reportId && !needsRefresh.value && !occupied.value)
const retryableBrowserSources = computed(() => {
  const sources = new Set<string>()
  if (showBrowserSourceCheck.value && browserSourceResults.size) {
    for (const item of report.value?.items ?? []) {
      const digest = browserSourceDigest(item)
      const result = digest && browserSourceResults.get(digest)
      if (digest && result && result.outcome !== 'checked') sources.add(digest)
    }
  }
  return sources
})
const issues = computed(() => {
  const entries = [], offlineItems = []
  for (const entry of collectAttentionEntries(groups.value)) {
    const { item } = entry
    if (item.reason === 'dataRecovery.reason.browserOfflineRequired'
      && ['browser-bookmarks', 'browser-mod-preferences', 'browser-draft'].includes(item.kind)
      && ['unavailable', 'runtime-pending'].includes(item.state)
      && !item.actions.length && !item.receiptState && !item.receiptGroup) offlineItems.push(item)
    else entries.push(entry)
  }
  return { entries, offlineItems }
})
const settledWithUnverifiedPrivateFields = computed(() => report.value?.planProgress?.phase === 'settled'
  && report.value.planProgress.items.some(item => item.privateFieldsUnverified))
const healthSummary = computed(() => report.value
  ? summarizeRecoveryHealth(report.value, inventory.value, settledWithUnverifiedPrivateFields.value)
  : undefined)

const receipts = computed(() => {
  const conflicts = new Map<string, { number: number, items: MetadataItem[] }>()
  let awaitingCheck = false, unavailable = false
  for (const item of report.value?.items ?? []) {
    if (item.receiptState === 'awaitingCheck') awaitingCheck = true
    if (item.receiptState === 'unavailable') unavailable = true
    if (item.receiptState !== 'conflict' || !item.receiptGroup) continue
    const group = conflicts.get(item.receiptGroup)
    if (group) group.items.push(item)
    else conflicts.set(item.receiptGroup, { number: conflicts.size + 1, items: [item] })
  }
  return { conflicts, awaitingCheck, unavailable }
})

const incompleteReceiptGroup = computed(() => {
  for (const { items } of receipts.value.conflicts.values()) {
    const count = clusterSelectedCount(items)
    if (count > 0 && count < items.length) return true
  }
  return false
})

const totalWaiting = computed(() => groups.value.reduce((sum, group) => sum + group.waitingCount, 0))
const allExpanded = computed(() => groups.value.length > 0
  && groups.value.every(group => expandedGroups[group.id] && group.clusters.every(cluster => expandedClusters[cluster.kind])))

const choices = computed(() => (report.value?.items ?? []).flatMap(item => {
  // 整文件还原使用独立的确认入口，不进入逐项选择。
  const action = selected.get(item.id)
  return action ? [{ item, action }] : []
}))
const previousPlan = computed(() => confirmation.value === 'plan' && choices.value.some(({ item }) => item.source === 'previous'))
const publicOnlyPlan = computed(() => confirmation.value === 'plan'
  && choices.value.some(({ item, action }) => action === 'restore' && publicOnlyRestore(item)))
const fullBackup = computed(() => report.value?.items.find(item => item.source === 'fullBackup'))
const mixedLayout = computed(() => choices.value.length > 1 && choices.value.some(({ item }) => item.kind === 'layout'))
const canChoose = computed(() => !!report.value?.reportId && !report.value.pending && !needsRefresh.value && !occupied.value)
const canPlan = computed(() => canChoose.value && choices.value.length > 0 && !mixedLayout.value && !incompleteReceiptGroup.value)
const canRestoreFullBackup = computed(() => canChoose.value && !!fullBackup.value)

const rebuildPreview = computed(() => report.value?.rebuild)
const rebuildItems = computed(() => rebuildPreview.value?.items ?? [])
const rebuildGroups = computed(() => {
  type Row = (typeof rebuildItems.value)[number]
  const games = new Map<string | undefined, { item: Row, number: number }[]>()
  const byId = new Map<string, Row>()
  for (const [index, item] of rebuildItems.value.entries()) {
    if (item.id) byId.set(item.id, item)
    const group = games.get(item.game)
    const entry = { item, number: index + 1 }
    if (group) group.push(entry)
    else games.set(item.game, [entry])
  }
  return { games, byId }
})
const rebuildChoices = computed(() => rebuildItems.value.flatMap((item, index) =>
  item.id && rebuildSelected.has(item.id) ? [{ item, number: index + 1 }] : []))
const canSelectRebuild = computed(() => canChoose.value && rebuildPreview.value?.blocker === null)
const canRebuild = computed(() => canSelectRebuild.value && (rebuildChoices.value.length
  ? rebuildChoices.value.every(({ item }) => !item.requires || rebuildSelected.has(item.requires))
  : rebuildPreview.value?.schemaOnly === true && rebuildGroups.value.byId.size === 0))

const profilePreview = computed(() => report.value?.browserProfileRebuild)
const profileChoices = computed(() => profilePreview.value?.items.flatMap((item, index) =>
  item.id && profileSelected.has(item.id) ? [{ item, number: index + 1 }] : []) ?? [])
const rebuildReceipts = computed(() => {
  const value = report.value
  return [
    { id: 'metadata-rebuild-receipt', time: value?.rebuiltAt, items: value?.databaseRebuildReceipt, scope: 'rebuild' as const },
    { id: 'metadata-profile-receipt', time: value?.browserProfileRebuiltAt, items: value?.browserProfileRebuildReceipt, scope: 'browserProfile' as const },
  ].filter(receipt => receipt.time != null)
})
const canSelectProfile = computed(() => canChoose.value && profilePreview.value?.blocker === null)
const canRebuildBrowserProfile = computed(() => canSelectProfile.value && profileChoices.value.length > 0)
const canManagePlan = computed(() => !!report.value?.pending && !needsRefresh.value && !occupied.value)
const canCancelPlan = computed(() => canManagePlan.value && report.value?.planProgress?.phase === 'queued')
const actionableCount = computed(() => (report.value?.items ?? []).filter(item => available(item).length > 0).length)
const portableReadBack = computed(() => Boolean(report.value?.planProgress?.phase === 'settled'
  && report.value.planProgress.items.some(item => item.source === 'portable' && item.verified)))

function label(group: string, value: string) {
  const key = `dataRecovery.${group}.${normalizeRecoveryKind(value)}`
  const translated = t(key)
  return translated === key ? value : translated
}

function rebuildReceiptKind(kind: string) {
  if (kind === 'database-schema') return t('dataRecovery.rebuild.schema')
  if (kind === 'database-other') return t('dataRecovery.rebuild.otherDatabaseValues')
  return label('kind', kind)
}

function reasonText(reason: string) {
  return reason.startsWith('dataRecovery.reason.') ? t(reason) : reason
}

function hasIncludedItem(items: MetadataItem[]) {
  return items.some(item => item.kind !== 'credential' && item.state !== 'excluded')
}

function date(milliseconds: number | null | undefined) {
  return milliseconds == null ? t('dataRecovery.notRecorded') : new Date(milliseconds).toLocaleString(preferences.values.language)
}

function available(item: MetadataItem) {
  if (item.source === 'fullBackup') return []
  if (item.kind === 'credential' || (item.receiptState && item.receiptState !== 'conflict')) return []
  if (item.state === 'consistent' && item.receiptState === 'conflict' && item.actions.includes('keep')) return ['keep'] as const
  if (passiveStates.includes(item.state)) return []
  return directions.filter(direction => item.actions.includes(direction))
}

function receiptLabel(item: MetadataItem) {
  const group = item.receiptGroup && receipts.value.conflicts.get(item.receiptGroup)
  return group ? t('dataRecovery.receipt.conflictGroup', { n: group.number }) : t(`dataRecovery.receipt.${item.receiptState}`)
}

function componentSection(item: MetadataItem) {
  if (item.kind !== 'installed-component' || item.receiptState || passiveStates.includes(item.state)) return
  if (item.key.startsWith('proton/')) return 'proton'
  if (item.key.startsWith('dxvk/')) return 'dxvk'
  if (item.key.startsWith('vkd3d/')) return 'vkd3d'
}

function directionLabel(item: MetadataItem, action: Action) {
  if (action === 'restore' && item.kind === 'installed-game') return t('dataRecovery.gameEvidence.restore')
  if (action === 'accept' && item.state === 'missing') return t('dataRecovery.acceptDeletion')
  if (action === 'restore' && item.source === 'backup') return t('dataRecovery.restoreBackup')
  if (action === 'restore' && item.source === 'previous') return t('dataRecovery.restorePrevious', { n: item.generation - 1 })
  return label('action', action)
}

function sourceBadge(item: MetadataItem) {
  if (item.source === 'fullBackup') return { tone: 'badge-warning', text: t('dataRecovery.fullBackup.source') }
  if (item.source === 'backup') return { tone: 'badge-warning', text: t('dataRecovery.backupSource') }
  if (item.source === 'previous') return { tone: 'badge-warning', text: t('dataRecovery.previousSource', { n: item.generation - 1 }) }
  if (item.generation > 0) return { tone: 'badge-info', text: t('dataRecovery.generation', { n: item.generation }) }
  return { tone: 'badge-ghost', text: t('dataRecovery.noGeneration') }
}

function previousImpact(item: MetadataItem) {
  const impact = t('dataRecovery.previousImpact', { latest: item.generation, n: item.generation - 1 })
  if (item.kind === 'config-home-games') return `${t('dataRecovery.previousHomeScope')} ${impact}`
  if (item.kind === 'game_launch_profiles') return `${t('dataRecovery.previousGameProfileScope')} ${impact}`
  return impact
}

function stateLabel(item: MetadataItem) {
  if (isResourceBusy(item)) return t('dataRecovery.state.resourceBusy')
  if (isBrowserSourceWaiting(item)) return t('dataRecovery.browserSource.waitingState')
  if (item.source === 'previous' && item.state === 'changed') return t('dataRecovery.state.previousAvailable')
  return label('state', item.state)
}

function itemStateTone(state: string): [string, string] {
  return stateTones[state] ?? ['badge-ghost', 'status-neutral']
}

function publicOnlyRestore(item: MetadataItem) {
  return item.kind === 'config-game' && item.state === 'corrupted'
    && (item.source === 'trusted' || item.source === 'backup' || item.source === undefined)
    && item.actions.includes('restore')
}

function hasDetails(item: MetadataItem) {
  return Boolean(
    item.source === 'previous' || item.source === 'fullBackup' || publicOnlyRestore(item) || item.fields.length
    || item.needsConfiguration?.length
    || item.reason
    || (!item.receiptState && !passiveStates.includes(item.state) && !item.actions.includes('restore')),
  )
}

function groupSelectedCount(group: RecoveryGroup) {
  return group.items.filter(item => selected.has(item.id)).length
}

function clusterSelectedCount(items: MetadataItem[]) {
  return items.filter(item => selected.has(item.id)).length
}

function applyExpansion(target: Record<string, boolean>, next: Record<string, boolean>) {
  for (const key of Object.keys(target)) delete target[key]
  Object.assign(target, next)
}

function toggleGroup(id: string) {
  expandedGroups[id] = !expandedGroups[id]
}

function toggleCluster(kind: string) {
  expandedClusters[kind] = !expandedClusters[kind]
}

function toggleAllGroups() {
  const open = !allExpanded.value
  for (const group of groups.value) {
    expandedGroups[group.id] = open
    for (const cluster of group.clusters) expandedClusters[cluster.kind] = open
  }
}

async function locateItem(item: MetadataItem) {
  expandedGroups[resolveGroupId(item.kind)] = true
  expandedClusters[item.kind] = true
  await nextTick()
  const target = document.getElementById(item.receiptState === 'conflict'
    ? `metadata-receipt-item-${item.id}` : `metadata-item-row-${item.id}`)
  target?.scrollIntoView?.({ block: 'center' })
  target?.focus()
}

function choose(item: MetadataItem, action?: Action) {
  if (!canChoose.value) return
  if (!action) {
    selected.delete(item.id)
    return
  }
  // 同一业务键的不同来源互斥，切换必须由用户明确选择。
  for (const other of report.value?.items ?? []) {
    if (other.kind === item.kind && other.key === item.key) selected.delete(other.id)
  }
  selected.set(item.id, action)
}

function chooseRebuild(selection: Set<string>, id: string | undefined, event: Event) {
  if (!id) return
  if ((event.target as HTMLInputElement).checked) selection.add(id)
  else selection.delete(id)
}

function clearSelections() {
  selected.clear()
  rebuildSelected.clear()
  profileSelected.clear()
}

useFeedbackNotice(() => failure.value && {
  type: 'error', title: t('settings.navigation.dataRecovery'), persistent: true, windowScope: true,
  text: [t(failure.value.key), failure.value.completed !== undefined && t('dataRecovery.gameEvidence.verifiedCopies', { n: failure.value.completed }),
    failure.value.operationId && t('dataRecovery.diagnostic', { id: failure.value.operationId })].filter(Boolean).join(' '),
})

function operationFailed(operation: Operation, reply?: IpcFailure) {
  const stale = reply?.errorCode === 'METADATA_REPORT_STALE'
  if (stale || operation !== 'history') {
    refreshRequired.value = true
    clearSelections()
  }
  const evidenceError = reply?.errorCode === 'METADATA_GAME_EVIDENCE_BUSY' ? 'gameEvidenceBusy'
    : reply?.errorCode === 'METADATA_GAME_EVIDENCE_PARTIAL' ? 'gameEvidencePartial' : operation
  const count = reply?.errorParams?.completed
  const completed = evidenceError === 'gameEvidencePartial' && typeof count === 'string' && /^[0-2]$/.test(count) ? count : undefined
  failure.value = { key: `dataRecovery.error.${stale ? 'stale' : evidenceError}`, operationId: reply?.operationId, completed }
}

async function withOperation(operation: Operation, request: () => Promise<void>) {
  if (busy.value || (checking.value && operation !== 'status')) return
  busy.value = operation
  failure.value = undefined
  try {
    await request()
  } catch {
    operationFailed(operation)
  } finally {
    busy.value = undefined
  }
}

function run<T>(operation: Operation, request: () => Promise<ProtonReply<T>>, read: (value: T) => void | Promise<void>) {
  return withOperation(operation, async () => {
    const result = await request()
    if (result && 'value' in result) await read(result.value)
    else operationFailed(operation, result ?? undefined)
  })
}

function readReport(value: MetadataStatus, sourceCheck = false) {
  offlineReceipt.value = undefined
  if (!sourceCheck) {
    browserSourceResults.clear()
    latestBrowserSource.value = undefined
  }
  repairedGame.value = undefined
  report.value = value
  clearSelections()
  refreshRequired.value = false
  const defaults = buildDefaultExpansion(groups.value)
  applyExpansion(expandedGroups, defaults.groups)
  applyExpansion(expandedClusters, defaults.clusters)
}

observe({
  pending: () => !!report.value && !needsRefresh.value && shouldRetryResourceCheck(report.value),
  blocked: () => !!busy.value || !!confirmation.value || selected.size + rebuildSelected.size + profileSelected.size > 0,
  onResult(reply, automatic) {
    failure.value = undefined
    if (reply === 'cancelled') return
    if (reply && 'value' in reply) {
      // 同一报告的重复后台复查只更新会话信息，保留用户选择的展开状态。
      if (automatic && report.value?.reportId === reply.value.reportId) report.value = reply.value
      else readReport(reply.value)
    } else {
      operationFailed('check', reply ?? undefined)
    }
  },
})

function refresh(operation: 'status' | 'check') {
  if (!bridge) return
  if (operation === 'status') {
    void run(operation, bridge.status, readReport)
  } else if (!occupied.value) {
    repairedGame.value = undefined
    failure.value = undefined
    clearSelections()
    check(report.value)
  }
}

function repairGameEvidence(item: MetadataItem) {
  const before = report.value
  if (!bridge || !before || !canChoose.value || !item.repairableGameEvidence || !before.items.includes(item)) return
  repairedGame.value = undefined
  void run('gameEvidence', () => bridge.repairGameEvidence(item.key, before.reportId), after => {
    readReport(after)
    const verified = after.items.some(row => row.kind === item.kind && row.key === item.key
      && row.source === 'trusted' && row.state === 'consistent' && !row.repairableGameEvidence)
    if (!verified) return operationFailed('gameEvidence')
    repairedGame.value = item.key.split('/')[0]
  })
}

function checkBrowserOffline() {
  if (!bridge || occupied.value) return
  const targets = issues.value.offlineItems.length ? issues.value.offlineItems : offlineReceipt.value?.targets
  if (!targets?.length) return
  void run('browserOffline', bridge.checkBrowserOffline, result => {
    if ('report' in result) readReport(result.report)
    offlineReceipt.value = browserCheckReceipt(targets, result)
  })
}

async function readBrowserSource(digest: string) {
  const before = report.value
  const request = bridge?.checkBrowserSource
  if (!request || !before?.reportId || !showBrowserSourceCheck.value) return
  const targets = before.items.filter(item => browserSourceDigest(item) === digest)
  if (!targets.length) return
  const reply = await request(digest, before.reportId).catch(() => undefined)
  if (!reply || !('value' in reply)) {
    operationFailed('browserSource', reply ?? undefined)
    return
  }
  const result = reply.value
  if ('report' in result) readReport(result.report, true)
  browserSourceResults.set(digest, browserCheckReceipt(targets, result))
  latestBrowserSource.value = digest
}

function checkBrowserSource(digest: string) {
  if (canCheckBrowserSource.value) void withOperation('browserSource', () => readBrowserSource(digest))
}

async function checkPendingBrowserSources() {
  if (!showBrowserSourceCheck.value) return
  // 仅核对本次修复报告列出的来源。每次读回会更新报告，下一项必须使用新的授权编号。
  for (const digest of inventory.value.browserSources.keys()) {
    await readBrowserSource(digest)
    if (needsRefresh.value) return
  }
}

async function requestCheckCancel() {
  failure.value = undefined
  const reply = await cancelCheck()
  if (reply !== undefined) failure.value = { key: 'dataRecovery.error.cancelCheck', operationId: reply?.operationId }
}

function cancelPlan() {
  if (bridge && canCancelPlan.value) void run('cancel', () => bridge.cancel(), readReport)
}

function canConfirm(mode: RecoveryConfirmationMode) {
  if (mode === 'safeRepair') return !occupied.value
  if (mode === 'plan') return canPlan.value
  if (mode === 'fullBackup') return canRestoreFullBackup.value
  if (mode === 'rebuild') return canRebuild.value
  if (mode === 'rebuildBrowserProfile') return canRebuildBrowserProfile.value
  return canManagePlan.value
}

async function open(mode: RecoveryConfirmationMode) {
  if (!canConfirm(mode)) return
  confirmation.value = mode
  await nextTick()
  confirmDialog.value?.showModal()
}

function dismiss() {
  confirmation.value = undefined
  confirmDialog.value?.close()
}

function confirm() {
  const mode = confirmation.value
  dismiss()
  if (!bridge || !mode || !canConfirm(mode)) return
  if (mode === 'safeRepair') {
    safeRepairResult.value = undefined
    void run(mode, bridge.safeRepair, async value => {
      if ('report' in value) {
        if (report.value?.reportId === value.report.reportId && !needsRefresh.value) report.value = value.report
        else readReport(value.report)
      }
      safeRepairResult.value = value
      if (value.outcome === 'noChange' || value.outcome === 'repaired') await checkPendingBrowserSources()
    })
    return
  }
  if (!report.value) return
  const reportId = report.value.reportId
  if (mode === 'plan' || mode === 'fullBackup') {
    const input: MetadataSelection = {
      reportId,
      items: mode === 'fullBackup' ? [{ id: fullBackup.value!.id, action: 'restore' }]
        : choices.value.map(({ item, action }) => ({ id: item.id, action })),
    }
    void run('plan', () => bridge.plan(input), readReport)
  } else if (mode === 'rebuild' || mode === 'rebuildBrowserProfile') {
    const items = mode === 'rebuild' ? rebuildSelected : profileSelected
    void run(mode, () => bridge[mode]({ reportId, items: [...items] }), readReport)
  } else {
    void run('restart', () => bridge.restart(), readReport)
  }
}

function historyPage(index: number, cursor?: string) {
  if (bridge) void run('history', () => cursor === undefined ? bridge.history() : bridge.history(cursor), value => {
    history.value = value
    historyIndex.value = index
    cursors[index] = cursor
  })
}

function handleHistoryPage(index: number, direction: 'prev' | 'next' | 'retry') {
  if (direction === 'prev') historyPage(index, cursors[index])
  else if (direction === 'next') historyPage(index, history.value?.nextCursor ?? undefined)
  else historyPage(0)
}

function toggleHistory() {
  historyOpen.value = !historyOpen.value
  if (historyOpen.value && !history.value) historyPage(0)
}

useInitialPageLoad(() => busy.value === 'status' || (!report.value && checking.value))
onMounted(() => {
  // status 可能重查等待中的资源；重新打开不是用户要求启动另一笔检查。
  const saved = retained.value
  if (!saved) refresh('status')
  else if (saved.report) readReport(saved.report)
})
</script>

<template>
  <SettingsForm class="maintenance-settings recovery-settings" :title="t('settings.navigation.dataRecovery')"
    :subtitle="bridge ? t('dataRecovery.description') : undefined">
    <template v-if="bridge" #action>
      <div class="toolbar-actions">
        <button id="metadata-check" type="button" class="btn btn-sm btn-primary" :disabled="occupied" @click="refresh('check')">
          <span v-if="manualChecking" class="loading loading-spinner loading-xs" aria-hidden="true" />
          <AppIcon v-else name="refresh" />
          {{ t('dataRecovery.check') }}
        </button>
        <button v-if="manualChecking" id="metadata-cancel-check" type="button" class="btn btn-sm btn-warning btn-soft"
          :disabled="!!cancelState" @click="requestCheckCancel">
          {{ t('dataRecovery.cancelCheck') }}
        </button>
        <button id="metadata-safe-repair" type="button" class="btn btn-sm" :disabled="occupied" @click="open('safeRepair')">
          <AppIcon name="shield" />
          {{ t('dataRecovery.safeRepair.action') }}
        </button>
      </div>
    </template>

    <div class="recovery-stack">
      <section v-if="!bridge" class="desktop-only">
        <span class="desktop-only__icon" aria-hidden="true"><AppIcon name="monitor" /></span>
        <p>{{ t('dataRecovery.desktopOnly') }}</p>
      </section>

      <template v-else>
        <div v-if="busy || manualChecking" class="working-banner"
          :class="{ 'initial-loading-hint': !report && busy === 'status' && !manualChecking }" role="status">
          <span class="loading loading-spinner loading-sm" aria-hidden="true" />
          <span>{{ t(cancelState === 'requested' ? 'dataRecovery.checkStopping' : manualChecking ? 'dataRecovery.checkRunning'
            : busy === 'browserSource' ? 'dataRecovery.browserSource.checking' : 'dataRecovery.working') }}</span>
        </div>

        <p v-if="repairedGame" id="metadata-game-evidence-result" role="status" class="alert alert-soft alert-success recovery-alert">
          {{ t('dataRecovery.gameEvidence.done', { game: repairedGame }) }}
        </p>

        <div v-if="unverified?.cancelled && !checking" id="metadata-check-cancelled" class="alert alert-soft alert-info recovery-alert" role="status">
          <span>{{ t(report ? 'dataRecovery.checkCancelled' : 'dataRecovery.checkCancelledNoReport') }}</span>
        </div>

        <div v-if="needsRefresh && !unverified?.cancelled" class="alert alert-soft alert-warning recovery-alert" role="status">
          <AppIcon name="refresh" />
          <span>{{ t('dataRecovery.refreshRequired') }}</span>
        </div>

        <SettingsPageSkeleton v-if="!report && (busy === 'status' || checking)" inline :rows="3" />

        <!-- 1. 健康概览 -->
        <RecoveryHealthOverview v-if="report && healthSummary" :report="report" :summary="healthSummary"
          :temporary-profile="temporaryProfile" :database-unavailable="databaseUnavailable" :occupied="occupied"
          :browser-source-count="inventory.pendingBrowserSources.length"
          :browser-source-check-count="inventory.browserSources.size"
          :label="label" :format-date="date" @recheck="refresh('check')" />

        <div v-if="safeRepairResult || (showBrowserSourceCheck && inventory.browserSources.size) || browserSourceResults.size"
          :id="safeRepairResult ? 'metadata-safe-repair-result' : undefined" class="space-y-3">
          <SafeRepairReceipt v-if="safeRepairResult" :result="safeRepairResult"
            :browser-sources="showBrowserSourceCheck && inventory.browserSources.size > 0" />
          <RecoveryBrowserSources v-if="(showBrowserSourceCheck && inventory.browserSources.size) || browserSourceResults.size"
            :groups="showBrowserSourceCheck ? inventory.browserSources : undefined"
            :results="browserSourceResults" :latest="latestBrowserSource" :retryable="retryableBrowserSources"
            :disabled="!canCheckBrowserSource" :label="label" @check="checkBrowserSource" />
        </div>

        <template v-if="report && healthSummary">
          <!-- 2. 异常中心 -->
          <RecoveryExceptionCenter :report="report" :entries="issues.entries" :receipts="receipts"
            :offline-count="issues.offlineItems.length" :offline-receipt="offlineReceipt" :checking-offline="busy === 'browserOffline'"
            :rebuild-receipts="rebuildReceipts" :selected="selected" :waiting-count="healthSummary.waitingCount"
            :can-choose="canChoose" :can-plan="canPlan" :can-restore-full-backup="canRestoreFullBackup"
            :can-cancel-plan="canCancelPlan" :can-manage-plan="canManagePlan" :occupied="occupied"
            :mixed-layout="mixedLayout" :incomplete-receipt-group="incompleteReceiptGroup"
            :label="label" :format-date="date" :state-label="stateLabel" :item-state-tone="itemStateTone"
            :source-badge="sourceBadge" :direction-label="directionLabel" :available="available"
            :receipt-label="receiptLabel" :component-section="componentSection" :previous-impact="previousImpact"
            :public-only-restore="publicOnlyRestore" :reason-text="reasonText"
            :rebuild-receipt-kind="rebuildReceiptKind" :cluster-selected-count="clusterSelectedCount"
            @choose="choose" @clear-selections="selected.clear()" @open-confirm="open"
            @cancel-plan="cancelPlan" @recheck="refresh('check')" @check-browser-offline="checkBrowserOffline"
            @repair-game-evidence="repairGameEvidence" @locate="locateItem" />

          <!-- 3. 数据保护与一致性 -->
          <RecoveryProtectedItems v-if="groups.length || !inventory.pendingBrowserSources.length" :report="report" :groups="groups"
            :expanded-groups="expandedGroups" :expanded-clusters="expandedClusters" :all-expanded="allExpanded"
            :selected="selected" :summary="healthSummary" :total-waiting="totalWaiting"
            :settled-with-unverified-private-fields="settledWithUnverifiedPrivateFields"
            :actionable-count="actionableCount" :can-choose="canChoose" :can-plan="canPlan"
            :show-browser-source-check="showBrowserSourceCheck" :can-check-browser-source="canCheckBrowserSource"
            :can-restore-full-backup="canRestoreFullBackup" :occupied="occupied"
            :mixed-layout="mixedLayout" :incomplete-receipt-group="incompleteReceiptGroup"
            :label="label" :state-label="stateLabel" :item-state-tone="itemStateTone"
            :source-badge="sourceBadge" :direction-label="directionLabel" :available="available"
            :receipt-label="receiptLabel" :component-section="componentSection" :previous-impact="previousImpact"
            :public-only-restore="publicOnlyRestore" :reason-text="reasonText" :has-details="hasDetails"
            :has-included-item="hasIncludedItem" :group-selected-count="groupSelectedCount"
            :cluster-selected-count="clusterSelectedCount"
            @toggle-group="toggleGroup" @toggle-cluster="toggleCluster" @toggle-all-groups="toggleAllGroups"
            @choose="choose" @open-confirm="open" @recheck="refresh('check')" @repair-game-evidence="repairGameEvidence"
            @check-browser-source="checkBrowserSource" />

          <!-- 4. 数据恢复（仅存在重建预览时展示） -->
          <RecoveryRebuildSection :report="report" :rebuild-groups="rebuildGroups"
            :rebuild-selected="rebuildSelected" :profile-selected="profileSelected"
            :can-select-rebuild="canSelectRebuild" :can-rebuild="canRebuild"
            :can-select-profile="canSelectProfile" :can-rebuild-browser-profile="canRebuildBrowserProfile"
            :label="label" :reason-text="reasonText" :rebuild-receipt-kind="rebuildReceiptKind"
            @toggle-rebuild="(id, event) => chooseRebuild(rebuildSelected, id, event)"
            @toggle-profile="(id, event) => chooseRebuild(profileSelected, id, event)"
            @open-confirm="open" />
        </template>

        <!-- 5–7. 次级维护与诊断工具（统一收纳，以细分隔线区分） -->
        <div class="utility-group" :class="{ 'initial-loading-hint': !report && busy === 'status' && !manualChecking }">
          <PortableSettings :bridge="bridge" :read-back="portableReadBack" @refresh="refresh('status')" />

          <RecoveryHistorySection v-if="report" :can-open="Boolean(report.reportId)" :open="historyOpen"
            :history="history" :history-index="historyIndex" :busy="busy === 'history'" :occupied="occupied"
            :label="label" :format-date="date" @toggle="toggleHistory" @page="handleHistoryPage" />

          <RecoveryAdvancedDiagnostics :bridge="bridge" :report="report" :pending-browser-sources="inventory.pendingBrowserSources"
            :temporary-profile="temporaryProfile" :database-unavailable="databaseUnavailable" :format-date="date" />
        </div>
      </template>
    </div>

    <RecoveryConfirmDialog v-if="bridge" ref="confirmDialog" :confirmation="confirmation" :choices="choices"
      :rebuild-choices="rebuildChoices" :profile-choices="profileChoices"
      :previous-plan="previousPlan" :public-only-plan="publicOnlyPlan"
      :can-submit="confirmation ? canConfirm(confirmation) : false"
      :label="label" :direction-label="directionLabel" :previous-impact="previousImpact"
      :public-only-restore="publicOnlyRestore" :reason-text="reasonText"
      @dismiss="dismiss" @confirm="confirm" />
  </SettingsForm>
</template>

<style scoped>
.recovery-settings :deep(a.btn) {
  text-decoration: none;
}

.recovery-settings :deep(.btn:not(.btn-primary):not(.btn-warning):not(.btn-ghost):not(.btn-link)) {
  border-color: var(--appearance-border);
  background: var(--color-base-200);
}

.recovery-settings :deep(.btn:not(.btn-primary):not(.btn-warning):not(.btn-ghost):not(.btn-link):hover:enabled) {
  border-color: color-mix(in srgb, var(--appearance-accent) 45%, var(--appearance-border));
  background: var(--hover);
}

.recovery-settings :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.recovery-settings :deep(:disabled) {
  color: var(--appearance-muted);
  cursor: default;
}

.recovery-settings :deep(.btn-primary:enabled) {
  color: var(--color-primary-content);
}

.recovery-settings :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 38%, var(--appearance-card));
}

.recovery-settings :deep(svg) {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

.toolbar-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.recovery-stack {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.875rem;
  min-inline-size: 0;
  container-type: inline-size;
}

.utility-group {
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.utility-group > :deep(* + *) {
  border-block-start: 1px solid var(--appearance-border);
}

.desktop-only {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 0.625rem;
  padding: 2rem 1rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--appearance-muted);
  font-size: 0.875rem;
  text-align: center;
}

.desktop-only__icon {
  display: grid;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--color-base-200);
}

.working-banner {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  padding: 0.5625rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.recovery-alert {
  font-size: 0.8125rem;
}

.recovery-stack > :deep(:not(.working-banner):not(.settings-skeleton):not(.initial-loading-hint):not(dialog)) {
  animation: content-reveal 200ms var(--ease-enter) backwards;
}

@media (prefers-reduced-motion: reduce) {
  .recovery-stack > :deep(:not(.working-banner):not(.settings-skeleton):not(.initial-loading-hint):not(dialog)) {
    animation: none;
  }
}
</style>
