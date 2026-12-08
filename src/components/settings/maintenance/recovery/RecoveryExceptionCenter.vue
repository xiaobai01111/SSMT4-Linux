<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/status.css'
import type { MetadataAction, MetadataItem, MetadataStatus } from '@/desktop/bridge'
import RecoveryGameVerify from './RecoveryGameVerify.vue'
import RecoveryPlanProgress from '../RecoveryPlanProgress.vue'
import { browserSourceCheckReason } from '../recoveryBrowserSource'
import { needsOriginalGameSite, type BrowserCheckReceipt, type RecoveryAttentionEntry } from '../recoveryGroups'

interface RebuildReceiptView {
  id: string
  time: number | null | undefined
  items?: NonNullable<MetadataStatus['databaseRebuildReceipt']>
  scope: 'rebuild' | 'browserProfile'
}

const props = defineProps<{
  report: MetadataStatus
  entries: RecoveryAttentionEntry[]
  offlineCount: number
  offlineReceipt?: BrowserCheckReceipt
  checkingOffline: boolean
  receipts: {
    conflicts: Map<string, { number: number, items: MetadataItem[] }>
    awaitingCheck: boolean
    unavailable: boolean
  }
  rebuildReceipts: RebuildReceiptView[]
  selected: Map<string, MetadataAction>
  waitingCount: number
  canChoose: boolean
  canPlan: boolean
  canRestoreFullBackup: boolean
  canCancelPlan: boolean
  canManagePlan: boolean
  occupied: boolean
  mixedLayout: boolean
  incompleteReceiptGroup: boolean
  label: (group: string, value: string) => string
  formatDate: (time: number | null | undefined) => string
  stateLabel: (item: MetadataItem) => string
  itemStateTone: (state: string) => [string, string]
  sourceBadge: (item: MetadataItem) => { tone: string, text: string }
  directionLabel: (item: MetadataItem, action: MetadataAction) => string
  available: (item: MetadataItem) => readonly MetadataAction[]
  receiptLabel: (item: MetadataItem) => string
  componentSection: (item: MetadataItem) => 'proton' | 'dxvk' | 'vkd3d' | undefined
  previousImpact: (item: MetadataItem) => string
  publicOnlyRestore: (item: MetadataItem) => boolean
  reasonText: (reason: string) => string
  rebuildReceiptKind: (kind: string) => string
  clusterSelectedCount: (items: MetadataItem[]) => number
}>()

const emit = defineEmits<{
  choose: [item: MetadataItem, action?: MetadataAction]
  clearSelections: []
  openConfirm: [mode: 'plan' | 'fullBackup' | 'restart']
  cancelPlan: []
  recheck: []
  checkBrowserOffline: []
  repairGameEvidence: [item: MetadataItem]
  locate: [item: MetadataItem]
}>()

const t = useUiText()
const receiptTones = { awaitingCheck: 'badge-info', conflict: 'badge-warning', unavailable: 'badge-error' } as const
const passiveStates = ['consistent', 'archived', 'runtime-pending', 'excluded']

const issueCount = computed(() => props.entries.length + Number(props.offlineCount > 0))

const hasActiveContent = computed(() => Boolean(
  issueCount.value || props.offlineReceipt
  || props.report.pending
  || props.report.planProgress?.phase === 'settled'
  || props.rebuildReceipts.length
  || props.receipts.awaitingCheck
  || props.receipts.unavailable
  || props.receipts.conflicts.size,
))

function stateHint(item: MetadataItem) {
  const key = `dataRecovery.center.exceptions.stateHint.${item.state === 'runtime-pending' ? 'runtimePending' : item.state}`
  const text = t(key)
  return text === key ? undefined : text
}

// 异常列表只突出非常规恢复来源（.bak、上一代、整文件），减少常规“可信代次”标签噪音。
function showSpecialSource(item: MetadataItem) {
  return item.source === 'backup' || item.source === 'previous' || item.source === 'fullBackup'
}
</script>

<template>
  <section class="exception-panel" :class="{ 'exception-panel--active': issueCount > 0 }" aria-labelledby="recovery-exceptions-heading">
    <div v-if="!hasActiveContent" class="exception-calm" role="status">
      <span class="status status-sm" :class="waitingCount ? 'status-info' : 'status-success'" aria-hidden="true" />
      <h3 id="recovery-exceptions-heading" class="exception-calm__title">{{ t('dataRecovery.center.exceptions.title') }}</h3>
      <span class="exception-calm__sep" aria-hidden="true">·</span>
      <p class="exception-calm__text">
        {{ t(waitingCount ? 'dataRecovery.center.exceptions.waitingOnly' : 'dataRecovery.center.exceptions.clean') }}
      </p>
    </div>

    <div v-else class="exception-wrap">
      <header class="exception-head">
        <div class="exception-head__left">
          <h3 id="recovery-exceptions-heading" class="exception-title">{{ t('dataRecovery.center.exceptions.title') }}</h3>
          <span v-if="issueCount" class="badge badge-sm badge-soft badge-warning tabular-nums">{{ issueCount }}</span>
        </div>
        <p class="exception-subtitle">{{ t('dataRecovery.center.exceptions.subtitle') }}</p>
      </header>

      <div v-if="receipts.awaitingCheck || receipts.unavailable || report.pending || report.planProgress?.phase === 'settled' || rebuildReceipts.length || receipts.conflicts.size"
        class="exception-alerts">
        <p v-if="receipts.awaitingCheck" id="metadata-receipt-awaiting-check" class="alert alert-soft alert-info recovery-alert" role="status">
          {{ t('dataRecovery.receipt.awaitingHelp') }}
        </p>
        <p v-if="receipts.unavailable" id="metadata-receipt-unavailable" class="alert alert-soft alert-warning recovery-alert" role="status">
          {{ t('dataRecovery.receipt.unavailableHelp') }}
        </p>

        <RecoveryPlanProgress v-if="report.pending || report.planProgress?.phase === 'settled'"
          :progress="report.planProgress" :pending="report.pending" :can-cancel="canCancelPlan"
          :can-restart="canManagePlan" :label="label" :format-date="formatDate"
          @cancel="emit('cancelPlan')" @restart="emit('openConfirm', 'restart')" />

        <section v-for="receipt in rebuildReceipts" :id="receipt.id" :key="receipt.id"
          class="alert alert-soft alert-vertical recovery-alert receipt-box"
          :class="receipt.items?.every(item => item.outcome === 'verified') ? 'alert-success' : 'alert-info'"
          :aria-labelledby="`${receipt.id}-title`">
          <p :id="`${receipt.id}-title`" role="status">
            {{ t(`dataRecovery.${receipt.scope}.receipt`, { time: formatDate(receipt.time) }) }}
          </p>
          <template v-if="receipt.items">
            <p>{{ t(`dataRecovery.rebuildReceipt.${receipt.scope}Scope`) }}</p>
            <ul class="receipt-list">
              <li v-for="item in receipt.items" :key="item.number" :data-number="item.number"
                :data-kind="item.kind" :data-outcome="item.outcome">
                {{ t('dataRecovery.rebuildReceipt.item', { n: item.number, kind: rebuildReceiptKind(item.kind) }) }}
                — {{ t(`dataRecovery.rebuildReceipt.${item.outcome}`) }}
              </li>
            </ul>
          </template>
          <p v-else>{{ t('dataRecovery.rebuildReceipt.legacy') }}</p>
        </section>

        <div v-if="receipts.conflicts.size" id="metadata-receipt-conflicts" class="alert alert-soft alert-warning alert-vertical recovery-alert conflict-box">
          <p id="metadata-receipt-conflict-help">{{ t('dataRecovery.receipt.conflictHelp') }}</p>
          <div v-for="group in receipts.conflicts.values()" :key="group.number" class="conflict-group" :data-receipt-conflict="group.number">
            <strong>{{ t('dataRecovery.receipt.groupProgress', { n: group.number, selected: clusterSelectedCount(group.items), total: group.items.length }) }}</strong>
            <ul class="conflict-members">
              <li v-for="item in group.items" :key="item.id">
                <button type="button" class="btn btn-link btn-xs conflict-link" @click="emit('locate', item)">
                  {{ label('kind', item.kind) }}: <bdi>{{ item.key }}</bdi>
                </button>
              </li>
            </ul>
          </div>
        </div>
      </div>

      <div v-if="offlineReceipt" id="metadata-browser-offline-result" :data-outcome="offlineReceipt.outcome"
        class="alert alert-soft" :class="offlineReceipt.outcome === 'checked' ? 'alert-info' : 'alert-warning'" role="status">
        <div>
          <p>{{ t(`dataRecovery.browserOffline.${offlineReceipt.outcome}`) }}</p>
          <p v-if="offlineReceipt.counts">{{ t('dataRecovery.browserOffline.counts', offlineReceipt.counts) }}</p>
        </div>
        <button v-if="!offlineCount && offlineReceipt.outcome !== 'checked'" type="button" class="btn btn-sm issue-browser-offline"
          :disabled="occupied" @click="emit('checkBrowserOffline')">{{ t('dataRecovery.browserOffline.action') }}</button>
      </div>
      <ul v-if="issueCount" class="issue-list">
        <li v-if="offlineCount" class="issue-item">
          <div class="issue-main">
            <strong class="issue-name">{{ t('dataRecovery.browserOffline.title', { n: offlineCount }) }}</strong>
            <p class="issue-text">{{ t('dataRecovery.browserOffline.scope') }}</p>
          </div>
          <div class="issue-actions">
            <button type="button" class="btn btn-sm issue-browser-offline" :disabled="occupied" @click="emit('checkBrowserOffline')">
              {{ t(checkingOffline ? 'dataRecovery.browserOffline.checking' : 'dataRecovery.browserOffline.action') }}
            </button>
          </div>
        </li>
        <li v-for="entry in entries" :key="entry.item.id" class="issue-item" :data-issue-kind="entry.item.kind"
          :data-key="entry.item.key" :class="{ 'issue-item--selected': selected.has(entry.item.id) }">
          <div class="issue-main">
            <div class="issue-header">
              <span class="issue-name">
                {{ entry.item.source === 'fullBackup' ? t('dataRecovery.fullBackup.item') : label('kind', entry.item.kind) }}
              </span>
              <code class="issue-key"><bdi>{{ entry.item.source === 'fullBackup' ? 'global.conf' : entry.item.key }}</bdi></code>
              <span class="badge badge-xs badge-soft" :class="itemStateTone(entry.item.state)[0]">
                {{ stateLabel(entry.item) }}
              </span>
              <span v-if="showSpecialSource(entry.item)" class="badge badge-xs badge-soft" :class="sourceBadge(entry.item).tone">
                {{ sourceBadge(entry.item).text }}
              </span>
              <span v-if="entry.item.receiptState" class="badge badge-xs badge-soft" :class="receiptTones[entry.item.receiptState]">
                {{ receiptLabel(entry.item) }}
              </span>
              <span class="issue-module">{{ t(entry.groupTitleKey) }}</span>
            </div>

            <div class="issue-details">
              <p v-if="entry.item.source === 'previous'" class="issue-text issue-text--warn">
                {{ previousImpact(entry.item) }}
              </p>
              <p v-if="entry.item.source === 'fullBackup'" class="issue-text issue-text--warn">
                {{ t('dataRecovery.fullBackup.impact') }}
              </p>
              <p v-if="publicOnlyRestore(entry.item)" class="issue-text issue-text--warn">
                {{ t('dataRecovery.publicOnly.impact') }}
              </p>
              <p v-if="entry.item.repairableGameEvidence" class="issue-text">{{ t('dataRecovery.gameEvidence.scope') }}</p>
              <p v-else-if="entry.item.reason" class="issue-text">
                <bdi>{{ reasonText(browserSourceCheckReason(entry.item) ?? entry.item.reason) }}</bdi>
              </p>
              <p v-else-if="stateHint(entry.item)" class="issue-text issue-text--muted">
                {{ stateHint(entry.item) }}
              </p>
              <div v-if="entry.item.fields.length || entry.item.needsConfiguration?.length" class="issue-meta">
                <span v-if="entry.item.fields.length" class="issue-meta__item">
                  {{ t('dataRecovery.fields', { n: entry.item.fields.length }) }} <code><bdi>{{ entry.item.fields.join(' · ') }}</bdi></code>
                </span>
                <span v-if="entry.item.needsConfiguration?.length" class="issue-meta__warn">
                  {{ t(publicOnlyRestore(entry.item) ? 'dataRecovery.publicOnly.roles'
                    : entry.item.source === 'previous' && entry.item.kind === 'game_launch_profiles'
                      ? 'dataRecovery.previousGameProfilePrivate' : 'dataRecovery.needsConfiguration') }}
                  <bdi>{{ entry.item.needsConfiguration.join(' · ') }}</bdi>
                </span>
              </div>
              <p v-else-if="!entry.item.repairableGameEvidence && !entry.item.reason && !entry.item.receiptState && !passiveStates.includes(entry.item.state) && !entry.item.actions.includes('restore')"
                class="issue-text issue-text--muted">
                {{ t('dataRecovery.noRestore') }}
              </p>
            </div>
          </div>

          <div class="issue-actions">
            <template v-if="entry.item.source === 'fullBackup'">
              <button type="button" class="btn btn-xs btn-warning btn-soft" :disabled="!canRestoreFullBackup"
                @click="emit('openConfirm', 'fullBackup')">
                {{ t('dataRecovery.fullBackup.review') }}
              </button>
            </template>
            <button v-else-if="entry.item.repairableGameEvidence" type="button" class="btn btn-xs btn-primary issue-game-evidence"
              :disabled="!canChoose" @click="emit('repairGameEvidence', entry.item)">
              {{ t('dataRecovery.gameEvidence.action') }}
            </button>
            <template v-else-if="available(entry.item).length">
              <button v-for="action in available(entry.item)" :key="action" type="button" class="btn btn-xs"
                :class="selected.get(entry.item.id) === action
                  ? (action === 'restore' ? 'btn-primary' : action === 'accept' ? 'btn-warning' : 'btn-active')
                  : undefined"
                :aria-pressed="selected.get(entry.item.id) === action"
                :disabled="!canChoose"
                @click="emit('choose', entry.item, selected.get(entry.item.id) === action ? undefined : action)">
                {{ directionLabel(entry.item, action) }}
              </button>
            </template>
            <template v-else-if="componentSection(entry.item)">
              <button type="button" class="btn btn-xs" :disabled="occupied" @click="emit('recheck')">
                {{ t('dataRecovery.check') }}
              </button>
              <NuxtLink v-if="!occupied" class="btn btn-xs issue-link-btn"
                :to="{ name: 'settings', query: { section: componentSection(entry.item) } }">
                {{ t(`settings.navigation.${componentSection(entry.item)}`) }}
              </NuxtLink>
              <button v-else type="button" class="btn btn-xs" disabled>
                {{ t(`settings.navigation.${componentSection(entry.item)}`) }}
              </button>
            </template>
            <button v-else-if="needsOriginalGameSite(entry.item)" class="btn btn-xs issue-game-recheck" type="button"
              :disabled="occupied" @click="emit('recheck')">{{ t('dataRecovery.gameEvidence.recheck') }}</button>
            <RecoveryGameVerify v-else-if="entry.item.kind === 'installed-game' && !entry.item.receiptState"
              :item="entry.item" :disabled="!canChoose" />
            <button type="button" class="btn btn-xs btn-ghost issue-locate" @click="emit('locate', entry.item)">
              {{ t('dataRecovery.center.exceptions.locate') }}
            </button>
          </div>
        </li>
      </ul>

      <div v-if="selected.size > 0 && !report.pending" class="selection-bar">
        <div class="selection-bar__text">
          <span>{{ t('dataRecovery.center.exceptions.selectedSummary', { n: selected.size }) }}</span>
          <span v-if="mixedLayout" class="selection-bar__warn">{{ t('dataRecovery.separateLayout') }}</span>
          <span v-if="incompleteReceiptGroup" class="selection-bar__warn">{{ t('dataRecovery.receipt.incomplete') }}</span>
        </div>
        <div class="selection-bar__actions">
          <button type="button" class="btn btn-xs" :disabled="!canChoose" @click="emit('clearSelections')">
            {{ t('dataRecovery.center.exceptions.clearSelection') }}
          </button>
          <button type="button" class="btn btn-xs btn-primary" :disabled="!canPlan" @click="emit('openConfirm', 'plan')">
            {{ t('dataRecovery.center.exceptions.reviewPlan') }}
          </button>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.exception-panel {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.exception-panel--active {
  border-color: color-mix(in srgb, var(--color-warning) 42%, var(--appearance-border));
}

.exception-calm {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4375rem 0.5rem;
  padding: 0.625rem var(--group-inset);
}

.exception-calm__title {
  margin: 0;
  font-size: 0.875rem;
  font-weight: 600;
}

.exception-calm__sep,
.exception-calm__text {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.exception-wrap {
  display: grid;
}

.exception-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem 1rem;
  padding: 0.75rem var(--group-inset);
  background: color-mix(in srgb, var(--color-base-200) 55%, var(--appearance-card));
}

.exception-head__left {
  display: flex;
  align-items: center;
  gap: 0.5rem;
}

.exception-title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
}

.exception-subtitle {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.exception-alerts {
  display: grid;
  gap: 0.5rem;
  padding: 0.75rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
}

.recovery-alert {
  font-size: 0.8125rem;
}

.receipt-box,
.conflict-box {
  justify-items: start;
  text-align: start;
}

.receipt-list,
.conflict-members {
  margin: 0.25rem 0 0;
  padding-inline-start: 1.25rem;
}

.conflict-group {
  display: grid;
  gap: 0.125rem;
}

.conflict-link {
  block-size: auto;
  max-inline-size: 100%;
  justify-content: flex-start;
  padding: 0.125rem 0.25rem;
  text-align: start;
  white-space: normal;
  overflow-wrap: anywhere;
}

.issue-list {
  display: grid;
  margin: 0;
  padding: 0;
  list-style: none;
  border-block-start: 1px solid var(--appearance-border);
}

.issue-item {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 1rem;
  padding: 0.75rem var(--group-inset);
  border-inline-start: 3px solid transparent;
  transition: background-color 0.12s;
}

.issue-item + .issue-item {
  border-block-start: 1px solid var(--appearance-border);
}

.issue-item:hover {
  background: var(--hover);
}

.issue-item--selected {
  border-inline-start-color: var(--color-primary);
  background: color-mix(in srgb, var(--appearance-accent) 7%, var(--appearance-card));
}

.issue-main {
  display: grid;
  gap: 0.25rem;
  flex: 1 1 20rem;
  min-inline-size: 0;
}

.issue-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem 0.5rem;
}

.issue-name {
  font-size: 0.875rem;
  font-weight: 600;
}

.issue-key {
  padding: 0.0625rem 0.375rem;
  border-radius: 0.25rem;
  background: var(--color-base-200);
  color: var(--text);
  font: 0.75rem/1.35 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.issue-module {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.issue-details {
  display: grid;
  gap: 0.1875rem;
  font-size: 0.8125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.issue-text { color: var(--text); }
.issue-text--warn { color: var(--color-warning); }
.issue-text--muted { color: var(--appearance-muted); }

.issue-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 0.25rem 0.875rem;
  font-size: 0.75rem;
}

.issue-meta__item {
  color: var(--appearance-muted);
}

.issue-meta__item code {
  color: var(--text);
  font: 0.75rem/1.35 ui-monospace, monospace;
}

.issue-meta__warn {
  color: var(--color-warning);
}

.issue-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 0.375rem;
  flex: none;
  max-inline-size: 100%;
  overflow-wrap: anywhere;
}

.issue-link-btn {
  text-decoration: none;
}

.issue-locate {
  color: var(--appearance-muted);
}

.selection-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  padding: 0.625rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
  background: color-mix(in srgb, var(--color-primary) 8%, var(--appearance-card));
  font-size: 0.8125rem;
}

.selection-bar__text {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 0.75rem;
  min-inline-size: 0;
}

.selection-bar__warn {
  color: var(--color-warning);
  font-size: 0.75rem;
}

.selection-bar__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem;
  margin-inline-start: auto;
}

.tabular-nums { font-variant-numeric: tabular-nums; }
.badge { white-space: nowrap; }
</style>
