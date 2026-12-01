<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/radio.css'
import 'daisyui/components/status.css'
import 'daisyui/components/table.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import type { IpcFailure, MetadataAction, MetadataHistoryPage, MetadataItem, MetadataSelection, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { usePreferencesStore } from '@/stores/preferences'
import {
  buildDefaultExpansion,
  buildRecoveryGroups,
  itemNeedsAttention,
  normalizeRecoveryKind,
  type RecoveryGroup,
} from './recoveryGroups'

const t = useUiText()
const preferences = usePreferencesStore()
const bridge = import.meta.client ? window.ssmt4Desktop?.metadata : undefined
type Operation = 'status' | 'check' | 'plan' | 'rebuild' | 'cancel' | 'restart' | 'history'
type Confirmation = 'plan' | 'rebuild' | 'restart'
type Action = MetadataAction
const directions = ['restore', 'accept'] as const
const report = shallowRef<MetadataStatus>()
const busy = ref<Operation>()
const failure = shallowRef<{ key: string, operationId?: string }>()
const needsRefresh = ref(false)
const selected = reactive(new Map<string, Action>())
const expandedGroups = reactive<Record<string, boolean>>({})
const expandedClusters = reactive<Record<string, boolean>>({})
const confirmation = ref<Confirmation>()
const dialog = useTemplateRef<HTMLDialogElement>('recoveryDialog')
const confirmationCopy = {
  plan: { title: 'confirmPlan', help: 'planHelp', submit: 'plan' },
  rebuild: { title: 'rebuild.confirm', help: 'rebuild.confirmHelp', submit: 'rebuild.save' },
  restart: { title: 'restart', help: 'restartHelp', submit: 'restart' },
}

const historyOpen = ref(false)
const history = shallowRef<MetadataHistoryPage>()
const historyIndex = ref(0)
const cursors: (string | undefined)[] = [undefined]

const stateTones: Record<string, [string, string]> = {
  consistent: ['badge-success', 'status-success'],
  changed: ['badge-warning', 'status-warning'],
  added: ['badge-warning', 'status-warning'],
  missing: ['badge-error', 'status-error'],
  unavailable: ['badge-error', 'status-error'],
  archived: ['badge-ghost', 'status-neutral'],
  'runtime-pending': ['badge-info', 'status-info'],
}
const rebuildTones = {
  trusted: 'badge-success',
  original: 'badge-warning',
  unavailable: 'badge-error',
  archive: 'badge-ghost',
}
const historyTones: Record<string, string> = {
  complete: 'badge-success',
  interrupted: 'badge-warning',
  failed: 'badge-error',
  deleted: 'badge-error',
  cancelled: 'badge-ghost',
  visibility: 'badge-info',
}

const groups = computed(() => buildRecoveryGroups(report.value?.items ?? []))
const totalAttention = computed(() => groups.value.reduce((sum, group) => sum + group.attentionCount, 0))
const allExpanded = computed(() => groups.value.length > 0
  && groups.value.every(group => expandedGroups[group.id] && group.clusters.every(cluster => expandedClusters[cluster.kind])))
const choices = computed(() => (report.value?.items ?? []).flatMap(item => {
  const action = selected.get(item.id)
  return action ? [{ item, action }] : []
}))
const mixedLayout = computed(() => choices.value.length > 1 && choices.value.some(({ item }) => item.kind === 'layout'))
const canChoose = computed(() => !!report.value?.reportId && !report.value.pending && !needsRefresh.value && !busy.value)
const canPlan = computed(() => canChoose.value && choices.value.length > 0 && !mixedLayout.value)
const canRebuild = computed(() => canChoose.value && report.value?.rebuild?.blocker === null)
const canManagePlan = computed(() => !!report.value?.pending && !needsRefresh.value && !busy.value)
const actionableCount = computed(() => (report.value?.items ?? []).filter(item => available(item).length > 0).length)

function label(group: string, value: string) {
  const key = `dataRecovery.${group}.${normalizeRecoveryKind(value)}`
  const translated = t(key)
  return translated === key ? value : translated
}

function date(milliseconds: number | null | undefined) {
  return milliseconds == null ? t('dataRecovery.notRecorded') : new Date(milliseconds).toLocaleString(preferences.values.language)
}

function available(item: MetadataItem) {
  if (['consistent', 'archived', 'runtime-pending'].includes(item.state)) return []
  return directions.filter(direction => item.actions.includes(direction))
}

function directionLabel(item: MetadataItem, action: Action) {
  if (action === 'accept' && item.state === 'missing') return t('dataRecovery.acceptDeletion')
  if (action === 'restore' && item.source === 'backup') return t('dataRecovery.restoreBackup')
  return label('action', action)
}

function sourceBadge(item: MetadataItem) {
  if (item.source === 'backup') return { tone: 'badge-warning', text: t('dataRecovery.backupSource') }
  if (item.generation > 0) return { tone: 'badge-info', text: t('dataRecovery.generation', { n: item.generation }) }
  return { tone: 'badge-ghost', text: t('dataRecovery.noGeneration') }
}

function itemStateTone(state: string) {
  return stateTones[state] ?? ['badge-ghost', 'status-neutral']
}

function historyStatusTone(status: string) {
  return historyTones[status] ?? 'badge-ghost'
}

function hasDetails(item: MetadataItem) {
  return Boolean(
    item.fields.length
    || item.needsConfiguration?.length
    || item.reason
    || (!['consistent', 'archived', 'runtime-pending'].includes(item.state) && !item.actions.includes('restore')),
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

function choose(item: MetadataItem, action?: Action) {
  if (!canChoose.value) return
  if (!action) {
    selected.delete(item.id)
    return
  }
  // 同一对象可以有可信副本和 .bak，但一个待办只允许选择其中一个来源。
  for (const other of report.value?.items ?? []) {
    if (other.kind === item.kind && other.key === item.key) selected.delete(other.id)
  }
  selected.set(item.id, action)
}

useFeedbackNotice(() => failure.value && {
  type: 'error', title: t('settings.navigation.dataRecovery'), persistent: true, windowScope: true,
  text: t(failure.value.key) + (failure.value.operationId ? ` ${t('dataRecovery.diagnostic', { id: failure.value.operationId })}` : ''),
})

async function run<T>(operation: Operation, request: () => Promise<ProtonReply<T>>, read: (value: T) => void) {
  if (busy.value) return
  busy.value = operation
  failure.value = undefined
  function reject(reply?: IpcFailure) {
    const stale = reply?.errorCode === 'METADATA_REPORT_STALE'
    if (stale || operation !== 'history') {
      needsRefresh.value = true
      selected.clear()
    }
    failure.value = { key: `dataRecovery.error.${stale ? 'stale' : operation}`, operationId: reply?.operationId }
  }
  try {
    const result = await request()
    if (result && 'value' in result) read(result.value)
    else reject(result ?? undefined)
  } catch {
    reject()
  } finally {
    busy.value = undefined
  }
}

function readReport(value: MetadataStatus) {
  report.value = value
  selected.clear()
  needsRefresh.value = false
  const defaults = buildDefaultExpansion(buildRecoveryGroups(value.items))
  applyExpansion(expandedGroups, defaults.groups)
  applyExpansion(expandedClusters, defaults.clusters)
}

function refresh(operation: 'status' | 'check') {
  if (bridge) void run(operation, () => bridge[operation](), readReport)
}

function cancelPlan() {
  if (bridge && canManagePlan.value) void run('cancel', () => bridge.cancel(), readReport)
}

function canConfirm(mode: Confirmation) {
  if (mode === 'plan') return canPlan.value
  if (mode === 'rebuild') return canRebuild.value
  return canManagePlan.value
}

async function open(mode: Confirmation) {
  if (!canConfirm(mode)) return
  confirmation.value = mode
  await nextTick()
  dialog.value?.showModal()
}

function dismiss() {
  confirmation.value = undefined
  dialog.value?.close()
}

function confirm() {
  const mode = confirmation.value
  dismiss()
  if (!bridge || !mode || !report.value || !canConfirm(mode)) return
  const reportId = report.value.reportId
  if (mode === 'plan') {
    const input: MetadataSelection = {
      reportId,
      items: choices.value.map(({ item, action }) => ({ id: item.id, action })),
    }
    void run('plan', () => bridge.plan(input), readReport)
  } else if (mode === 'rebuild') {
    void run('rebuild', () => bridge.rebuild(reportId), readReport)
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

function toggleHistory() {
  historyOpen.value = !historyOpen.value
  if (historyOpen.value && !history.value) historyPage(0)
}

onMounted(() => refresh('status'))
</script>

<template>
  <SettingsForm class="maintenance-settings recovery-settings" :title="t('settings.navigation.dataRecovery')"
    :subtitle="bridge ? t('dataRecovery.description') : undefined">
    <template v-if="bridge" #action>
      <div class="toolbar-actions">
        <button id="metadata-check" type="button" class="btn btn-sm" :disabled="!!busy" @click="refresh('check')">
          <span v-if="busy === 'check'" class="loading loading-spinner loading-xs" aria-hidden="true" />
          <AppIcon v-else name="refresh" />
          {{ t('dataRecovery.check') }}
        </button>
        <button v-if="report?.reportId" type="button" class="btn btn-sm" :class="{ 'btn-active': historyOpen }"
          :disabled="!!busy" aria-controls="metadata-history" :aria-expanded="historyOpen" @click="toggleHistory">
          <AppIcon name="layers" />
          {{ t(historyOpen ? 'dataRecovery.closeHistory' : 'dataRecovery.openHistory') }}
        </button>
      </div>
    </template>

    <div class="recovery-stack">
      <section v-if="!bridge" class="card card-border section-card">
        <div class="card-body">
          <div class="empty-state empty-state--compact">
            <span class="empty-icon" aria-hidden="true"><AppIcon name="monitor" /></span>
            <p>{{ t('dataRecovery.desktopOnly') }}</p>
          </div>
        </div>
      </section>

      <template v-else>
        <div v-if="busy" class="working-banner" role="status">
          <span class="loading loading-spinner loading-sm" aria-hidden="true" />
          <span>{{ t('dataRecovery.working') }}</span>
        </div>

        <div v-if="needsRefresh" class="alert alert-soft alert-warning recovery-alert" role="status">
          <AppIcon name="refresh" />
          <span>{{ t('dataRecovery.refreshRequired') }}</span>
        </div>

        <template v-if="report">
          <dl class="overview-stats">
            <div class="overview-stat">
              <span class="overview-icon" :class="report.mode === 'recovery' ? 'overview-icon--warn' : 'overview-icon--ok'" aria-hidden="true">
                <AppIcon name="shield" />
              </span>
              <div class="overview-meta">
                <dt class="overview-label">{{ t('dataRecovery.mode') }}</dt>
                <dd class="overview-value">
                  <span class="status status-sm" :class="report.mode === 'recovery' ? 'status-warning' : 'status-success'" aria-hidden="true" />
                  <span>{{ label('mode', report.mode) }}</span>
                </dd>
              </div>
            </div>

            <div class="overview-stat">
              <span class="overview-icon"
                :class="report.interrupted == null ? 'overview-icon--muted' : report.interrupted ? 'overview-icon--danger' : 'overview-icon--ok'"
                aria-hidden="true">
                <AppIcon name="monitor" />
              </span>
              <div class="overview-meta">
                <dt class="overview-label">{{ t('dataRecovery.lastSession') }}</dt>
                <dd class="overview-value overview-value--text">
                  <span class="status status-sm"
                    :class="report.interrupted == null ? 'status-neutral' : report.interrupted ? 'status-error' : 'status-success'"
                    aria-hidden="true" />
                  <span>{{ t(report.interrupted == null ? 'dataRecovery.notRecorded' : report.interrupted ? 'dataRecovery.interrupted' : 'dataRecovery.notInterrupted') }}</span>
                </dd>
              </div>
            </div>

            <div class="overview-stat">
              <span class="overview-icon" aria-hidden="true"><AppIcon name="cpu" /></span>
              <div class="overview-meta">
                <dt class="overview-label">{{ t('dataRecovery.started') }}</dt>
                <dd class="overview-value tabular-nums">{{ date(report.startedAt == null ? null : report.startedAt * 1000) }}</dd>
              </div>
            </div>

            <div class="overview-stat">
              <span class="overview-icon" aria-hidden="true"><AppIcon name="box" /></span>
              <div class="overview-meta">
                <dt class="overview-label">{{ t('dataRecovery.closed') }}</dt>
                <dd class="overview-value tabular-nums">{{ date(report.closedAt == null ? null : report.closedAt * 1000) }}</dd>
              </div>
            </div>
          </dl>

          <dl class="recovery-directory">
            <div class="recovery-directory__row">
              <dt class="recovery-directory__label">
                <AppIcon name="folder" />
                <span>{{ t('dataRecovery.directory') }}</span>
              </dt>
              <dd class="recovery-directory__path"><code><bdi>{{ report.directory }}</bdi></code></dd>
            </div>
          </dl>

          <div v-if="report.pending" class="alert alert-soft alert-warning pending-banner" role="status">
            <div class="pending-banner__info">
              <span class="status status-warning" aria-hidden="true" />
              <p>{{ t('dataRecovery.pending') }}</p>
            </div>
            <div class="pending-banner__actions">
              <button id="metadata-cancel" type="button" class="btn btn-sm" :disabled="!canManagePlan" @click="cancelPlan">
                <AppIcon name="close" />{{ t('dataRecovery.cancelPlan') }}
              </button>
              <button id="metadata-restart" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
                :disabled="!canManagePlan" @click="open('restart')">
                <AppIcon name="refresh" />{{ t('dataRecovery.restart') }}
              </button>
            </div>
          </div>

          <p v-if="report.rebuiltAt != null" id="metadata-rebuild-receipt" class="alert alert-soft alert-success recovery-alert" role="status">
            {{ t('dataRecovery.rebuild.receipt', { time: date(report.rebuiltAt) }) }}
          </p>

          <section v-if="report.rebuild" id="metadata-rebuild-preview" class="card card-border section-card"
            aria-labelledby="metadata-rebuild-heading">
            <div class="card-body">
              <header class="section-head">
                <h3 id="metadata-rebuild-heading" class="section-title">{{ t('dataRecovery.rebuild.title') }}</h3>
                <button id="metadata-rebuild" type="button" class="btn btn-sm" aria-haspopup="dialog"
                  :disabled="!canRebuild" @click="open('rebuild')">
                  {{ t('dataRecovery.rebuild.review') }}
                </button>
              </header>
              <p class="section-note">{{ t('dataRecovery.rebuild.description') }}</p>
              <p v-if="report.rebuild.blocker !== null" class="alert alert-soft alert-warning recovery-alert" role="alert">
                {{ t('dataRecovery.rebuild.blocked') }} <bdi>{{ report.rebuild.blocker }}</bdi>
              </p>

              <div v-if="report.rebuild.items.length" class="table-panel">
                <div class="table-scroll">
                  <table class="table table-sm recovery-table">
                    <thead>
                      <tr>
                        <th scope="col">{{ t('dataRecovery.item') }}</th>
                        <th scope="col">{{ t('dataRecovery.stateLabel') }}</th>
                        <th scope="col">{{ t('dataRecovery.details') }}</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr v-for="item in report.rebuild.items" :key="`${item.kind}:${item.key}`" :data-rebuild-status="item.status">
                        <th scope="row" class="item-cell">
                          <span v-if="item.kind === 'database' && item.key === '*'" class="item-kind">
                            {{ t('dataRecovery.rebuild.otherDatabaseValues') }}
                          </span>
                          <span v-else class="item-identity">
                            <span class="item-kind">{{ label('kind', item.kind) }}</span>
                            <code class="item-key"><bdi>{{ item.key }}</bdi></code>
                          </span>
                        </th>
                        <td>
                          <span class="badge badge-sm badge-soft" :class="rebuildTones[item.status]">
                            {{ t(`dataRecovery.rebuild.status.${item.status}`) }}
                          </span>
                        </td>
                        <td class="details-cell">
                          <bdi v-if="item.needsConfiguration.length" class="detail-line detail-line--warn">
                            {{ t('dataRecovery.needsConfiguration') }} {{ item.needsConfiguration.join(' · ') }}
                          </bdi>
                          <span v-else class="muted-dash" aria-hidden="true">—</span>
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </div>
            </div>
          </section>

          <section class="card card-border section-card" aria-labelledby="metadata-items-heading">
            <div class="card-body">
              <header class="section-head">
                <div class="section-head__title">
                  <h3 id="metadata-items-heading" class="section-title">{{ t('dataRecovery.items') }}</h3>
                  <template v-if="report.items.length">
                    <span class="badge badge-sm badge-soft tabular-nums" :class="totalAttention > 0 ? 'badge-warning' : 'badge-success'">
                      {{ totalAttention > 0 ? t('dataRecovery.group.attention', { n: totalAttention }) : t('dataRecovery.group.consistent') }}
                    </span>
                    <span class="badge badge-sm badge-ghost tabular-nums">{{ report.items.length }}</span>
                  </template>
                </div>
                <div v-if="groups.length" class="section-head__actions">
                  <button id="metadata-toggle-groups" type="button" class="btn btn-xs" @click="toggleAllGroups">
                    {{ t(allExpanded ? 'dataRecovery.collapseAll' : 'dataRecovery.expandAll') }}
                  </button>
                </div>
              </header>

              <div v-if="!report.items.length" class="empty-state empty-state--compact">
                <span class="empty-icon" aria-hidden="true"><AppIcon name="shield" /></span>
                <p>{{ t('dataRecovery.empty') }}</p>
              </div>

              <div v-else class="recovery-groups">
                <section v-for="group in groups" :key="group.id" class="recovery-group"
                  :class="{ 'recovery-group--attention': group.attentionCount > 0 }"
                  :data-recovery-group="group.id" :aria-labelledby="`metadata-group-title-${group.id}`">
                  <button type="button" class="recovery-group__trigger"
                    :aria-expanded="Boolean(expandedGroups[group.id])"
                    :aria-controls="`metadata-group-body-${group.id}`"
                    @click="toggleGroup(group.id)">
                    <span class="recovery-group__main">
                      <span class="recovery-group__icon"
                        :class="group.attentionCount > 0 ? 'recovery-group__icon--warn' : 'recovery-group__icon--ok'"
                        aria-hidden="true">
                        <AppIcon :name="group.icon" />
                      </span>
                      <span class="recovery-group__labels">
                        <span :id="`metadata-group-title-${group.id}`" class="recovery-group__title">{{ t(group.titleKey) }}</span>
                        <span class="recovery-group__sub">{{ group.clusters.map(cluster => label('kind', cluster.kind)).join(' · ') }}</span>
                      </span>
                    </span>
                    <span class="recovery-group__meta">
                      <span v-if="groupSelectedCount(group) > 0" class="badge badge-xs badge-soft badge-info tabular-nums">
                        {{ t('dataRecovery.group.selected', { n: groupSelectedCount(group) }) }}
                      </span>
                      <span class="badge badge-xs badge-soft tabular-nums"
                        :class="group.attentionCount > 0 ? 'badge-warning' : 'badge-success'">
                        {{ group.attentionCount > 0 ? t('dataRecovery.group.attention', { n: group.attentionCount }) : t('dataRecovery.group.consistent') }}
                      </span>
                      <span class="badge badge-xs badge-ghost tabular-nums">{{ group.items.length }}</span>
                      <AppIcon name="chevron" class="recovery-group__chevron" />
                    </span>
                  </button>

                  <div v-show="expandedGroups[group.id]" :id="`metadata-group-body-${group.id}`" class="recovery-group__body">
                    <div v-for="cluster in group.clusters" :key="cluster.kind" class="kind-cluster"
                      :data-recovery-kind="cluster.kind">
                      <button type="button" class="kind-cluster__trigger"
                        :aria-expanded="Boolean(expandedClusters[cluster.kind])"
                        :aria-controls="`metadata-kind-body-${cluster.kind}`"
                        @click="toggleCluster(cluster.kind)">
                        <span class="kind-cluster__main">
                          <AppIcon name="chevron" class="kind-cluster__chevron" />
                          <span class="kind-cluster__title">{{ label('kind', cluster.kind) }}</span>
                        </span>
                        <span class="kind-cluster__meta">
                          <span v-if="clusterSelectedCount(cluster.items) > 0" class="badge badge-xs badge-soft badge-info tabular-nums">
                            {{ t('dataRecovery.group.selected', { n: clusterSelectedCount(cluster.items) }) }}
                          </span>
                          <span class="badge badge-xs badge-soft tabular-nums"
                            :class="cluster.attentionCount > 0 ? 'badge-warning' : 'badge-success'">
                            {{ cluster.attentionCount > 0 ? t('dataRecovery.group.attention', { n: cluster.attentionCount }) : t('dataRecovery.group.consistent') }}
                          </span>
                          <span class="badge badge-xs badge-ghost tabular-nums">{{ cluster.items.length }}</span>
                        </span>
                      </button>

                      <div v-show="expandedClusters[cluster.kind]" :id="`metadata-kind-body-${cluster.kind}`" class="table-panel">
                        <div class="table-scroll">
                          <table class="table table-sm recovery-table">
                            <thead>
                              <tr>
                                <th scope="col">{{ t('dataRecovery.item') }}</th>
                                <th scope="col">{{ t('dataRecovery.stateLabel') }}</th>
                                <th scope="col">{{ t('dataRecovery.details') }}</th>
                                <th scope="col">{{ t('dataRecovery.directions') }}</th>
                              </tr>
                            </thead>
                            <tbody>
                              <tr v-for="item in cluster.items" :key="item.id" :data-kind="item.kind" :data-key="item.key"
                                :data-source="item.source ?? 'trusted'"
                                :class="{
                                  'row--selected': selected.has(item.id),
                                  'row--attention': itemNeedsAttention(item),
                                }">
                                <th scope="row" class="item-cell">
                                  <div class="item-identity">
                                    <span class="item-kind">{{ label('kind', item.kind) }}</span>
                                    <code class="item-key"><bdi>{{ item.key }}</bdi></code>
                                    <span class="badge badge-xs badge-soft item-source" :class="sourceBadge(item).tone">
                                      {{ sourceBadge(item).text }}
                                    </span>
                                  </div>
                                </th>
                                <td class="state-cell">
                                  <span class="badge badge-sm badge-soft state-badge" :class="itemStateTone(item.state)[0]">
                                    <span class="status status-xs" :class="itemStateTone(item.state)[1]" aria-hidden="true" />
                                    <span>{{ label('state', item.state) }}</span>
                                  </span>
                                </td>
                                <td class="details-cell">
                                  <div v-if="hasDetails(item)" class="detail-stack">
                                    <p v-if="item.fields.length" class="detail-line">
                                      <strong>{{ t('dataRecovery.fields', { n: item.fields.length }) }}</strong> <code class="detail-code"><bdi>{{ item.fields.join(' · ') }}</bdi></code>
                                    </p>
                                    <p v-if="item.needsConfiguration?.length" class="detail-line detail-line--warn">
                                      <strong>{{ t('dataRecovery.needsConfiguration') }}</strong> <bdi>{{ item.needsConfiguration.join(' · ') }}</bdi>
                                    </p>
                                    <p v-if="item.reason" class="detail-line detail-line--note">
                                      <bdi>{{ item.reason }}</bdi>
                                    </p>
                                    <p v-else-if="!['consistent', 'archived', 'runtime-pending'].includes(item.state) && !item.actions.includes('restore')"
                                      class="detail-line detail-line--muted">
                                      {{ t('dataRecovery.noRestore') }}
                                    </p>
                                  </div>
                                  <span v-else class="muted-dash" aria-hidden="true">—</span>
                                </td>
                                <td class="directions-cell">
                                  <fieldset v-if="available(item).length" class="direction-group" :disabled="!canChoose">
                                    <legend class="sr-only">{{ t('dataRecovery.itemDirections', { kind: label('kind', item.kind), key: item.key }) }}</legend>
                                    <label class="direction-option" :class="{ 'direction-option--active': !selected.has(item.id) }">
                                      <input type="radio" class="radio radio-xs" :name="item.id" value="skip"
                                        :checked="!selected.has(item.id)" @change="choose(item)">
                                      <span>{{ t('dataRecovery.skip') }}</span>
                                    </label>
                                    <label v-for="action in available(item)" :key="action" class="direction-option"
                                      :class="{
                                        'direction-option--restore': selected.get(item.id) === action && action === 'restore',
                                        'direction-option--accept': selected.get(item.id) === action && action === 'accept',
                                      }">
                                      <input type="radio" class="radio radio-xs" :class="action === 'restore' ? 'radio-primary' : 'radio-warning'"
                                        :name="item.id" :value="action" :checked="selected.get(item.id) === action"
                                        @change="choose(item, action)">
                                      <span>{{ directionLabel(item, action) }}</span>
                                    </label>
                                  </fieldset>
                                  <span v-else class="muted-dash" aria-hidden="true">—</span>
                                </td>
                              </tr>
                            </tbody>
                          </table>
                        </div>
                      </div>
                    </div>
                  </div>
                </section>
              </div>

              <div v-if="mixedLayout || (!report.pending && actionableCount > 0)" class="section-footer">
                <p v-if="mixedLayout" class="alert alert-soft alert-warning footer-alert" role="status">
                  {{ t('dataRecovery.separateLayout') }}
                </p>
                <div v-if="!report.pending && actionableCount > 0" class="footer-actions">
                  <button id="metadata-plan" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
                    :disabled="!canPlan" @click="open('plan')">
                    {{ t('dataRecovery.plan') }}
                  </button>
                </div>
              </div>
            </div>
          </section>
        </template>

        <div v-show="historyOpen" id="metadata-history">
          <section v-if="historyOpen" class="card card-border section-card" aria-labelledby="metadata-history-heading">
            <div class="card-body">
              <header class="section-head">
                <div class="section-head__title">
                  <h3 id="metadata-history-heading" class="section-title">{{ t('dataRecovery.history.title') }}</h3>
                  <span v-if="history" class="badge badge-sm badge-ghost tabular-nums">{{ history.rows.length }}</span>
                </div>
              </header>

              <p class="section-note">{{ t('dataRecovery.history.readOnly') }}</p>

              <template v-if="history">
                <div v-if="!history.rows.length" class="empty-state empty-state--compact">
                  <p>{{ t('dataRecovery.history.empty') }}</p>
                </div>
                <div v-else class="table-panel">
                  <div class="table-scroll">
                    <table class="table table-sm recovery-table">
                      <thead>
                        <tr>
                          <th scope="col">{{ t('dataRecovery.item') }}</th>
                          <th scope="col">{{ t('dataRecovery.stateLabel') }}</th>
                          <th scope="col">{{ t('dataRecovery.details') }}</th>
                          <th scope="col">{{ t('dataRecovery.history.updated') }}</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr v-for="(row, index) in history.rows" :key="row.cursor ?? index">
                          <th scope="row" class="item-cell">
                            <div class="item-identity">
                              <span class="item-kind">{{ label('kind', row.kind) }}</span>
                              <code class="item-key"><bdi>{{ row.runId ?? row.jobId ?? row.key }}</bdi></code>
                            </div>
                          </th>
                          <td class="state-cell">
                            <div class="history-state">
                              <span class="badge badge-sm badge-soft" :class="historyStatusTone(row.status)">
                                {{ label('historyStatus', row.status) }}
                              </span>
                              <span v-if="row.hidden" class="badge badge-xs badge-ghost">
                                {{ t('dataRecovery.history.hidden') }}
                              </span>
                            </div>
                          </td>
                          <td class="details-cell">
                            <div class="detail-stack">
                              <p v-if="row.subjectKind" class="detail-line">
                                {{ label('historySubject', row.subjectKind) }} <code class="detail-code"><bdi>{{ row.subjectId }}</bdi></code>
                              </p>
                              <p v-if="row.runId && row.jobId" class="detail-line">{{ t('dataRecovery.history.job', { id: row.jobId }) }}</p>
                              <p v-if="row.action" class="detail-line">{{ label('historyAction', row.action) }}</p>
                              <p v-if="row.stageCount != null" class="detail-line detail-line--muted">
                                {{ t('dataRecovery.history.stageCount', { n: row.stageCount }) }}
                              </p>
                              <p v-if="row.retryOf" class="detail-line detail-line--muted">
                                {{ t('dataRecovery.history.retryOf', { id: row.retryOf }) }}
                              </p>
                              <p v-if="row.revision" class="detail-line detail-line--muted">
                                {{ t('dataRecovery.history.revision', { n: row.revision }) }}
                              </p>
                            </div>
                          </td>
                          <td class="date-cell">{{ date(row.updatedMs) }}</td>
                        </tr>
                      </tbody>
                    </table>
                  </div>
                </div>

                <nav v-if="historyIndex || history.nextCursor" class="history-pagination" :aria-label="t('dataRecovery.history.pages')">
                  <button type="button" class="btn btn-sm" :disabled="!!busy || !historyIndex"
                    @click="historyPage(historyIndex - 1, cursors[historyIndex - 1])">
                    {{ t('dataRecovery.history.previous') }}
                  </button>
                  <button type="button" class="btn btn-sm" :disabled="!!busy || !history.nextCursor"
                    @click="historyPage(historyIndex + 1, history.nextCursor ?? undefined)">
                    {{ t('dataRecovery.history.next') }}
                  </button>
                </nav>
              </template>

              <div v-else-if="busy === 'history'" class="empty-state empty-state--compact" role="status">
                <span class="loading loading-spinner loading-sm" aria-hidden="true" />
                <span>{{ t('dataRecovery.working') }}</span>
              </div>

              <div v-else-if="!busy" class="history-retry">
                <button type="button" class="btn btn-sm" @click="historyPage(0)">{{ t('settings.retry') }}</button>
              </div>
            </div>
          </section>
        </div>
      </template>
    </div>

    <dialog v-if="bridge" id="metadata-confirmation" ref="recoveryDialog" class="modal" aria-labelledby="metadata-confirm-title"
      aria-describedby="metadata-confirm-help" @cancel.prevent="dismiss">
      <div v-if="confirmation" class="modal-box confirm-box">
        <header class="confirm-head">
          <span class="confirm-icon" :class="confirmation === 'plan' ? 'confirm-icon--primary' : 'confirm-icon--warn'" aria-hidden="true">
            <AppIcon :name="confirmation === 'restart' ? 'refresh' : 'shield'" />
          </span>
          <h3 id="metadata-confirm-title" class="confirm-title">
            {{ t(`dataRecovery.${confirmationCopy[confirmation].title}`) }}
          </h3>
        </header>
        <p id="metadata-confirm-help" class="confirm-help">
          {{ t(`dataRecovery.${confirmationCopy[confirmation].help}`) }}
        </p>
        <ul v-if="confirmation === 'plan'" class="confirm-list">
          <li v-for="{ item, action } in choices" :key="item.id" class="confirm-item">
            <strong :class="action === 'restore' ? 'confirm-dir--restore' : 'confirm-dir--accept'">{{ directionLabel(item, action) }}</strong> — {{ label('kind', item.kind) }}: <code class="confirm-key"><bdi>{{ item.key }}</bdi></code>
          </li>
        </ul>
        <form method="dialog" class="modal-action confirm-actions" @submit.prevent="confirm">
          <button type="button" class="btn btn-sm" autofocus @click="dismiss">{{ t('dataRecovery.goBack') }}</button>
          <button id="metadata-confirm" type="submit" class="btn btn-sm btn-primary" :disabled="!canConfirm(confirmation)">
            {{ t(`dataRecovery.${confirmationCopy[confirmation].submit}`) }}
          </button>
        </form>
      </div>
    </dialog>
  </SettingsForm>
</template>

<style scoped>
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

.recovery-settings svg {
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

.toolbar-actions .btn-active:enabled {
  border-color: var(--appearance-accent);
  background: var(--selected);
  color: var(--appearance-accent);
}

.recovery-stack {
  display: grid;
  gap: 1rem;
  min-inline-size: 0;
  container-type: inline-size;
}

.working-banner {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  padding: 0.625rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.recovery-alert {
  font-size: 0.875rem;
}

.overview-stats {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 0.75rem;
  margin: 0;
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
  inline-size: 2.375rem;
  block-size: 2.375rem;
  border-radius: 0.625rem;
  background: color-mix(in srgb, var(--appearance-accent) 14%, transparent);
  color: var(--appearance-accent);
}

.overview-icon--ok {
  background: color-mix(in srgb, var(--color-success) 15%, transparent);
  color: var(--color-success);
}

.overview-icon--warn {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.overview-icon--danger {
  background: color-mix(in srgb, var(--color-error) 15%, transparent);
  color: var(--color-error);
}

.overview-icon--muted {
  background: var(--color-base-200);
  color: var(--appearance-muted);
}

.overview-icon svg {
  inline-size: 1.2rem;
  block-size: 1.2rem;
}

.overview-meta {
  display: grid;
  gap: 0.1875rem;
  min-inline-size: 0;
}

.overview-label {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.overview-value {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
  line-height: 1.35;
  overflow-wrap: anywhere;
}

.overview-value--text {
  font-size: 0.875rem;
  font-weight: 600;
}

.recovery-directory {
  margin: 0;
  padding: 0.75rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font-size: 0.8125rem;
}

.recovery-directory__row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4375rem 0.75rem;
  min-inline-size: 0;
}

.recovery-directory__label {
  display: inline-flex;
  align-items: center;
  gap: 0.4375rem;
  flex: none;
  color: var(--appearance-muted);
  font-weight: 500;
}

.recovery-directory__path {
  margin: 0;
  min-inline-size: 0;
  color: var(--text);
  overflow-wrap: anywhere;
}

.recovery-directory__path code {
  font: 0.8125rem/1.45 ui-monospace, monospace;
}

.pending-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1rem;
}

.pending-banner__info {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  min-inline-size: 0;
  flex: 1 1 18rem;
}

.pending-banner__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  margin-inline-start: auto;
}

.pending-banner__actions .btn:not(.btn-primary):enabled {
  background: var(--appearance-card);
  color: var(--text);
}

.section-card {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
}

.section-card .card-body {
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

.section-head__title,
.section-head__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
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

.section-head .badge-ghost {
  border-color: var(--appearance-border);
  background: var(--color-base-200);
  color: var(--appearance-muted);
}

.section-note {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 0.625rem;
  padding: 2.25rem 1rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.875rem;
  text-align: center;
}

.empty-state--compact {
  padding: 1.75rem 1rem;
}

.empty-icon {
  display: grid;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  border-radius: 0.625rem;
  background: var(--appearance-card);
  border: 1px solid var(--appearance-border);
  color: var(--appearance-muted);
}

.empty-icon svg {
  inline-size: 1.25rem;
  block-size: 1.25rem;
}

.recovery-groups {
  display: grid;
  gap: 0.75rem;
}

.recovery-group {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--color-base-200);
}

.recovery-group--attention {
  border-color: color-mix(in srgb, var(--color-warning) 42%, var(--appearance-border));
}

.recovery-group__trigger {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 0.875rem;
  inline-size: 100%;
  padding: 0.75rem 0.875rem;
  border: 0;
  background: transparent;
  color: var(--text);
  text-align: start;
  cursor: pointer;
  transition: background-color 0.12s;
}

.recovery-group__trigger:hover {
  background: var(--hover);
}

.recovery-group__main {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-inline-size: 0;
  flex: 1 1 14rem;
}

.recovery-group__icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2rem;
  block-size: 2rem;
  border-radius: 0.5rem;
}

.recovery-group__icon--warn {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.recovery-group__icon--ok {
  background: color-mix(in srgb, var(--color-success) 14%, transparent);
  color: var(--color-success);
}

.recovery-group__labels {
  display: grid;
  gap: 0.125rem;
  min-inline-size: 0;
}

.recovery-group__title {
  font-size: 0.9375rem;
  font-weight: 650;
  line-height: 1.3;
}

.recovery-group__sub {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  line-height: 1.35;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.recovery-group__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem;
  margin-inline-start: auto;
}

.recovery-group__meta .badge-ghost,
.kind-cluster__meta .badge-ghost {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
  color: var(--appearance-muted);
}

.recovery-group__chevron,
.kind-cluster__chevron {
  color: var(--appearance-muted);
  transition: transform 0.15s;
}

.recovery-group__trigger[aria-expanded='false'] .recovery-group__chevron,
.kind-cluster__trigger[aria-expanded='false'] .kind-cluster__chevron {
  transform: rotate(-90deg);
}

.recovery-group__body {
  display: grid;
  gap: 0.625rem;
  padding: 0 0.75rem 0.75rem;
  border-block-start: 1px solid var(--appearance-border);
  padding-block-start: 0.75rem;
}

.kind-cluster {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
}

.kind-cluster__trigger {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  inline-size: 100%;
  padding: 0.5625rem 0.75rem;
  border: 0;
  background: var(--color-base-100);
  color: var(--text);
  text-align: start;
  cursor: pointer;
  transition: background-color 0.12s;
}

.kind-cluster__trigger:hover {
  background: var(--hover);
}

.kind-cluster__main {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  min-inline-size: 0;
}

.kind-cluster__title {
  font-size: 0.875rem;
  font-weight: 600;
}

.kind-cluster__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem;
  margin-inline-start: auto;
}

.kind-cluster > .table-panel {
  border: 0;
  border-radius: 0;
  border-block-start: 1px solid var(--appearance-border);
}

.table-panel {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
}

.table-scroll {
  overflow-x: auto;
  scrollbar-width: thin;
}

.recovery-table {
  inline-size: 100%;
}

.recovery-table :where(th, td) {
  padding: 0.75rem 0.875rem;
  vertical-align: top;
  text-align: start;
}

.recovery-table thead tr {
  background: var(--color-base-200);
}

.recovery-table thead th {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
  white-space: nowrap;
}

.recovery-table tbody tr {
  border-block-start: 1px solid var(--appearance-border);
  transition: background-color 0.12s;
}

.recovery-table tbody tr:hover {
  background: var(--hover);
}

.recovery-table tbody tr.row--attention {
  box-shadow: inset 3px 0 0 var(--color-warning);
}

.recovery-table tbody tr.row--selected {
  background: color-mix(in srgb, var(--appearance-accent) 6%, transparent);
}

.item-cell {
  min-inline-size: 11.5rem;
}

.item-identity {
  display: grid;
  justify-items: start;
  gap: 0.3125rem;
}

.item-kind {
  font-size: 0.875rem;
  font-weight: 600;
  line-height: 1.35;
}

.item-key {
  padding: 0.125rem 0.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.3rem;
  background: var(--color-base-200);
  color: var(--text);
  font: 0.75rem/1.35 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.item-source {
  margin-block-start: 0.0625rem;
}

.state-cell {
  white-space: nowrap;
}

.state-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.375rem;
}

.history-state {
  display: grid;
  justify-items: start;
  gap: 0.3125rem;
}

.details-cell {
  min-inline-size: 13rem;
  max-inline-size: 28rem;
  overflow-wrap: anywhere;
}

.detail-stack {
  display: grid;
  gap: 0.3125rem;
  font-size: 0.8125rem;
  line-height: 1.45;
}

.detail-line {
  color: var(--text);
}

.detail-line--warn {
  color: var(--color-warning);
}

.detail-line--note {
  color: var(--appearance-muted);
}

.detail-line--muted {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.detail-code {
  font: 0.75rem/1.4 ui-monospace, monospace;
}

.muted-dash {
  color: var(--appearance-muted);
}

.directions-cell {
  min-inline-size: 12rem;
}

.direction-group {
  display: grid;
  gap: 0.3125rem;
  min-inline-size: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

.direction-option {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  padding: 0.3125rem 0.5625rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
  color: var(--text);
  font-size: 0.8125rem;
  line-height: 1.35;
  cursor: pointer;
  transition: background-color 0.12s, border-color 0.12s;
}

.direction-group:not(:disabled) .direction-option:hover {
  background: var(--hover);
}

.direction-option--active {
  background: var(--color-base-200);
}

.direction-option--restore {
  border-color: color-mix(in srgb, var(--color-primary) 60%, var(--appearance-border));
  background: color-mix(in srgb, var(--color-primary) 12%, var(--color-base-100));
  font-weight: 600;
}

.direction-option--accept {
  border-color: color-mix(in srgb, var(--color-warning) 60%, var(--appearance-border));
  background: color-mix(in srgb, var(--color-warning) 12%, var(--color-base-100));
  font-weight: 600;
}

.direction-group:disabled .direction-option {
  opacity: 0.6;
  cursor: default;
}

.date-cell {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.section-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem 1rem;
  padding-block-start: 0.5rem;
  border-block-start: 1px solid var(--appearance-border);
}

.footer-alert {
  flex: 1 1 20rem;
  font-size: 0.8125rem;
}

.footer-actions {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin-inline-start: auto;
}

.history-pagination {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 0.5rem;
}

.history-retry {
  display: flex;
  justify-content: flex-start;
}

.confirm-box {
  display: grid;
  gap: 0.875rem;
  max-inline-size: min(34rem, calc(100vw - 2rem));
  padding: 1.25rem 1.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--text);
}

#metadata-confirmation::backdrop {
  background: color-mix(in srgb, #000 45%, transparent);
  backdrop-filter: blur(3px);
}

.confirm-actions .btn:not(.btn-primary):enabled {
  background: var(--color-base-200);
  color: var(--text);
}

.confirm-head {
  display: flex;
  align-items: center;
  gap: 0.75rem;
}

.confirm-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.25rem;
  block-size: 2.25rem;
  border-radius: 0.625rem;
}

.confirm-icon--primary {
  background: color-mix(in srgb, var(--color-primary) 15%, transparent);
  color: var(--appearance-accent);
}

.confirm-icon--warn {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.confirm-title {
  margin: 0;
  font-size: 1.0625rem;
  font-weight: 650;
}

.confirm-help {
  color: var(--appearance-muted);
  font-size: 0.875rem;
  line-height: 1.55;
}

.confirm-list {
  display: grid;
  gap: 0.375rem;
  max-block-size: 14rem;
  overflow-y: auto;
  margin: 0;
  padding: 0.625rem;
  list-style: none;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  scrollbar-width: thin;
}

.confirm-item {
  padding: 0.4375rem 0.625rem;
  border-radius: calc(var(--radius-field) - 0.125rem);
  background: var(--appearance-card);
  border: 1px solid var(--appearance-border);
  font-size: 0.8125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.confirm-dir--restore {
  color: var(--appearance-accent);
}

.confirm-dir--accept {
  color: var(--color-warning);
}

.confirm-key {
  font: 0.75rem/1.4 ui-monospace, monospace;
}

.confirm-actions {
  margin: 0.25rem 0 0;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.badge {
  white-space: nowrap;
}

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

@container (max-width: 58rem) {
  .overview-stats {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@container (max-width: 34rem) {
  .overview-stats {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .recovery-table tbody tr,
  .direction-option,
  .recovery-group__trigger,
  .kind-cluster__trigger,
  .recovery-group__chevron,
  .kind-cluster__chevron {
    transition: none;
  }
}
</style>
