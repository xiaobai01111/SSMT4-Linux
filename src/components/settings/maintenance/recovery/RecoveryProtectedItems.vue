<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/radio.css'
import 'daisyui/components/status.css'
import 'daisyui/components/table.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataAction, MetadataItem, MetadataStatus } from '@/desktop/bridge'
import { isResourceBusy } from '@/shared/metadata-status'
import { browserSourceCheckReason, browserSourceDigest, isBrowserSourceWaiting } from '../recoveryBrowserSource'
import { itemNeedsAttention, needsOriginalGameSite, type RecoveryGroup, type RecoveryHealthSummary } from '../recoveryGroups'

const props = defineProps<{
  report: MetadataStatus
  groups: RecoveryGroup[]
  expandedGroups: Record<string, boolean>
  expandedClusters: Record<string, boolean>
  allExpanded: boolean
  selected: Map<string, MetadataAction>
  summary: RecoveryHealthSummary
  totalWaiting: number
  settledWithUnverifiedPrivateFields: boolean
  actionableCount: number
  canChoose: boolean
  canPlan: boolean
  showBrowserSourceCheck: boolean
  canCheckBrowserSource: boolean
  canRestoreFullBackup: boolean
  occupied: boolean
  mixedLayout: boolean
  incompleteReceiptGroup: boolean
  label: (group: string, value: string) => string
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
  hasDetails: (item: MetadataItem) => boolean
  hasIncludedItem: (items: MetadataItem[]) => boolean
  groupSelectedCount: (group: RecoveryGroup) => number
  clusterSelectedCount: (items: MetadataItem[]) => number
}>()

const emit = defineEmits<{
  toggleGroup: [id: string]
  toggleCluster: [kind: string]
  toggleAllGroups: []
  choose: [item: MetadataItem, action?: MetadataAction]
  openConfirm: [mode: 'plan' | 'fullBackup']
  recheck: []
  repairGameEvidence: [item: MetadataItem]
  checkBrowserSource: [digest: string]
}>()

const t = useUiText()
type StatusFilter = 'all' | 'attention' | 'consistent' | 'other'
const filter = ref<StatusFilter>('all')
const receiptTones = { awaitingCheck: 'badge-info', conflict: 'badge-warning', unavailable: 'badge-error' } as const
const passiveStates = ['consistent', 'archived', 'runtime-pending', 'excluded']

// 切换报告时回到完整视角，避免筛选条件遮住新出现的异常。
watch(() => props.report.reportId, () => { filter.value = 'all' })

function matchesFilter(item: MetadataItem) {
  if (filter.value === 'all') return true
  if (filter.value === 'attention') return itemNeedsAttention(item)
  if (filter.value === 'consistent') return item.state === 'consistent' && !item.receiptState
  return item.state === 'excluded' || item.state === 'archived' || isResourceBusy(item) || isBrowserSourceWaiting(item)
}

const visibleGroups = computed(() => {
  if (filter.value === 'all') return props.groups
  return props.groups.flatMap(group => {
    const clusters = group.clusters
      .map(cluster => ({ ...cluster, items: cluster.items.filter(matchesFilter) }))
      .filter(cluster => cluster.items.length > 0)
    if (!clusters.length) return []
    return [{ ...group, clusters, items: clusters.flatMap(cluster => cluster.items) }]
  })
})

const showFilters = computed(() => {
  const items = props.groups.flatMap(group => group.items)
  if (items.length < 2) return false
  const buckets = new Set(items.map(item =>
    itemNeedsAttention(item) ? 'attention' : item.state === 'consistent' && !item.receiptState ? 'consistent' : 'other'))
  return buckets.size > 1
})

function filterOptions() {
  return [
    { id: 'all' as const, label: t('dataRecovery.center.protection.filterAll') },
    { id: 'attention' as const, label: t('dataRecovery.center.protection.filterAttention') },
    { id: 'consistent' as const, label: t('dataRecovery.center.protection.filterConsistent') },
    { id: 'other' as const, label: t('dataRecovery.center.protection.filterOther') },
  ]
}
</script>

<template>
  <section class="protection-panel" aria-labelledby="metadata-items-heading">
    <header class="section-head">
      <div class="section-head__title">
        <h3 id="metadata-items-heading" class="section-title">{{ t('dataRecovery.items') }}</h3>
        <template v-if="summary.totalCount">
          <span v-if="summary.attentionCount || (!settledWithUnverifiedPrivateFields && !summary.waitingCount && summary.protectedCount)"
            class="badge badge-sm badge-soft tabular-nums" :class="summary.attentionCount > 0 ? 'badge-warning' : 'badge-success'">
            {{ summary.attentionCount > 0 ? t('dataRecovery.group.attention', { n: summary.attentionCount }) : t('dataRecovery.group.consistent') }}
          </span>
          <span v-if="totalWaiting" class="badge badge-sm badge-soft badge-info tabular-nums">
            {{ t('dataRecovery.group.waiting', { n: totalWaiting }) }}
          </span>
          <span class="badge badge-sm badge-ghost tabular-nums">{{ summary.totalCount }}</span>
        </template>
      </div>

      <div v-if="groups.length" class="section-head__actions">
        <div v-if="showFilters" class="filter-bar" role="group" :aria-label="t('dataRecovery.stateLabel')">
          <button v-for="option in filterOptions()" :key="option.id" type="button" class="filter-tab"
            :class="{ 'filter-tab--active': filter === option.id }" :aria-pressed="filter === option.id"
            @click="filter = option.id">
            {{ option.label }}
          </button>
        </div>
        <button id="metadata-toggle-groups" type="button" class="btn btn-xs" @click="emit('toggleAllGroups')">
          {{ t(allExpanded ? 'dataRecovery.collapseAll' : 'dataRecovery.expandAll') }}
        </button>
      </div>
    </header>

    <div v-if="!summary.totalCount" class="empty-state">
      <p>{{ t('dataRecovery.empty') }}</p>
    </div>

    <div v-else-if="!visibleGroups.length" class="empty-state">
      <p>{{ t('dataRecovery.center.protection.noMatches') }}</p>
    </div>

    <div v-else class="recovery-groups">
      <section v-for="group in visibleGroups" :key="group.id" class="recovery-group"
        :class="{ 'recovery-group--attention': group.attentionCount > 0 }"
        :data-recovery-group="group.id" :aria-labelledby="`metadata-group-title-${group.id}`">
        <button type="button" class="recovery-group__trigger"
          :aria-expanded="Boolean(expandedGroups[group.id])"
          :aria-controls="`metadata-group-body-${group.id}`"
          @click="emit('toggleGroup', group.id)">
          <span class="recovery-group__main">
            <span class="recovery-group__icon"
              :class="group.attentionCount ? 'recovery-group__icon--warn' : group.waitingCount ? 'recovery-group__icon--info'
                : hasIncludedItem(group.items) ? 'recovery-group__icon--ok' : 'recovery-group__icon--muted'"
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
            <span v-if="group.attentionCount || (!settledWithUnverifiedPrivateFields && !group.waitingCount && hasIncludedItem(group.items))"
              class="badge badge-xs badge-soft tabular-nums" :class="group.attentionCount > 0 ? 'badge-warning' : 'badge-success'">
              {{ group.attentionCount > 0 ? t('dataRecovery.group.attention', { n: group.attentionCount }) : t('dataRecovery.group.consistent') }}
            </span>
            <span v-if="group.waitingCount" class="badge badge-xs badge-soft badge-info tabular-nums">
              {{ t('dataRecovery.group.waiting', { n: group.waitingCount }) }}
            </span>
            <span class="count-pill tabular-nums">{{ group.items.length }}</span>
            <AppIcon name="chevron" class="recovery-group__chevron" />
          </span>
        </button>

        <div v-show="expandedGroups[group.id]" :id="`metadata-group-body-${group.id}`" class="recovery-group__body">
          <div v-for="cluster in group.clusters" :key="cluster.kind" class="kind-cluster" :data-recovery-kind="cluster.kind">
            <button type="button" class="kind-cluster__trigger"
              :aria-expanded="Boolean(expandedClusters[cluster.kind])"
              :aria-controls="`metadata-kind-body-${cluster.kind}`"
              @click="emit('toggleCluster', cluster.kind)">
              <span class="kind-cluster__main">
                <AppIcon name="chevron" class="kind-cluster__chevron" />
                <span class="kind-cluster__title">{{ label('kind', cluster.kind) }}</span>
              </span>
              <span class="kind-cluster__meta">
                <span v-if="clusterSelectedCount(cluster.items) > 0" class="badge badge-xs badge-soft badge-info tabular-nums">
                  {{ t('dataRecovery.group.selected', { n: clusterSelectedCount(cluster.items) }) }}
                </span>
                <span v-if="cluster.attentionCount || (!settledWithUnverifiedPrivateFields && !cluster.waitingCount && hasIncludedItem(cluster.items))"
                  class="badge badge-xs badge-soft tabular-nums" :class="cluster.attentionCount > 0 ? 'badge-warning' : 'badge-success'">
                  {{ cluster.attentionCount > 0 ? t('dataRecovery.group.attention', { n: cluster.attentionCount }) : t('dataRecovery.group.consistent') }}
                </span>
                <span v-if="cluster.waitingCount" class="badge badge-xs badge-soft badge-info tabular-nums">
                  {{ t('dataRecovery.group.waiting', { n: cluster.waitingCount }) }}
                </span>
                <span class="count-pill tabular-nums">{{ cluster.items.length }}</span>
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
                      :data-source="item.source ?? 'trusted'" :data-receipt-state="item.receiptState"
                      :id="item.receiptState === 'conflict' ? `metadata-receipt-item-${item.id}` : `metadata-item-row-${item.id}`"
                      tabindex="-1"
                      :class="{
                        'row--selected': selected.has(item.id),
                        'row--attention': itemNeedsAttention(item),
                      }">
                      <th scope="row" class="item-cell">
                        <div class="item-identity">
                          <span class="item-kind">{{ item.source === 'fullBackup' ? t('dataRecovery.fullBackup.item') : label('kind', item.kind) }}</span>
                          <div class="item-subrow">
                            <code class="item-key"><bdi>{{ item.source === 'fullBackup' ? 'global.conf' : item.key }}</bdi></code>
                            <span v-if="item.state !== 'excluded'" class="badge badge-xs badge-soft item-source" :class="sourceBadge(item).tone">
                              {{ sourceBadge(item).text }}
                            </span>
                          </div>
                        </div>
                      </th>
                      <td class="state-cell">
                        <span class="badge badge-sm badge-soft state-badge" :class="itemStateTone(item.state)[0]">
                          <span class="status status-xs" :class="itemStateTone(item.state)[1]" aria-hidden="true" />
                          <span>{{ stateLabel(item) }}</span>
                        </span>
                        <div v-if="item.receiptState" class="receipt-tag">
                          <span class="badge badge-xs badge-soft" :class="receiptTones[item.receiptState]">
                            {{ receiptLabel(item) }}
                          </span>
                        </div>
                      </td>
                      <td class="details-cell">
                        <div v-if="hasDetails(item)" class="detail-stack">
                          <p v-if="item.source === 'previous'" class="detail-line detail-line--warn" data-previous-impact>
                            {{ previousImpact(item) }}
                          </p>
                          <p v-if="item.source === 'fullBackup'" id="metadata-full-backup-impact" class="detail-line detail-line--warn">
                            {{ t('dataRecovery.fullBackup.impact') }}
                          </p>
                          <p v-if="item.fields.length && !isResourceBusy(item)" class="detail-line">
                            <strong>{{ t('dataRecovery.fields', { n: item.fields.length }) }}</strong> <code class="detail-code"><bdi>{{ item.fields.join(' · ') }}</bdi></code>
                          </p>
                          <div v-if="publicOnlyRestore(item)" :id="`metadata-public-only-${item.id}`" class="detail-line detail-line--warn" data-public-only-impact>
                            <p>{{ t('dataRecovery.publicOnly.impact') }}</p>
                            <p v-if="item.needsConfiguration?.length">
                              <strong>{{ t('dataRecovery.publicOnly.roles') }}</strong> <bdi>{{ item.needsConfiguration.join(' · ') }}</bdi>
                            </p>
                          </div>
                          <p v-else-if="item.needsConfiguration?.length" class="detail-line detail-line--warn">
                            <strong>{{ t(item.source === 'previous' && item.kind === 'game_launch_profiles'
                              ? 'dataRecovery.previousGameProfilePrivate' : 'dataRecovery.needsConfiguration') }}</strong> <bdi>{{ item.needsConfiguration.join(' · ') }}</bdi>
                          </p>
                          <p v-if="item.repairableGameEvidence" class="detail-line">{{ t('dataRecovery.gameEvidence.scope') }}</p>
                          <p v-else-if="item.reason" class="detail-line detail-line--note">
                            <bdi>{{ reasonText(browserSourceCheckReason(item) ?? item.reason) }}</bdi>
                          </p>
                          <p v-else-if="!item.receiptState && !passiveStates.includes(item.state) && !item.actions.includes('restore')"
                            class="detail-line detail-line--muted">
                            {{ t('dataRecovery.noRestore') }}
                          </p>
                          <button v-if="showBrowserSourceCheck && browserSourceDigest(item)" :data-browser-source-check="browserSourceDigest(item)"
                            :disabled="!canCheckBrowserSource" type="button" class="btn btn-xs"
                            @click="emit('checkBrowserSource', browserSourceDigest(item)!)">
                            {{ t(item.state === 'unavailable' ? 'dataRecovery.browserSource.retry' : 'dataRecovery.browserSource.action') }}
                          </button>
                          <p v-else-if="browserSourceDigest(item)" class="detail-line detail-line--note">
                            {{ t('dataRecovery.browserSource.normalWindow') }}
                          </p>
                        </div>
                        <span v-else class="muted-dash" aria-hidden="true">—</span>
                      </td>
                      <td class="directions-cell">
                        <button v-if="item.source === 'fullBackup'" id="metadata-full-backup" type="button" class="btn btn-xs btn-warning btn-soft"
                          aria-haspopup="dialog" aria-describedby="metadata-full-backup-impact" :disabled="!canRestoreFullBackup"
                          @click="emit('openConfirm', 'fullBackup')">
                          {{ t('dataRecovery.fullBackup.review') }}
                        </button>
                        <button v-else-if="item.repairableGameEvidence" type="button" class="btn btn-xs btn-primary"
                          :disabled="!canChoose" @click="emit('repairGameEvidence', item)">{{ t('dataRecovery.gameEvidence.action') }}</button>
                        <fieldset v-else-if="available(item).length" class="direction-group" :disabled="!canChoose"
                          :aria-describedby="item.receiptState === 'conflict' ? 'metadata-receipt-conflict-help' : undefined">
                          <legend class="sr-only">{{ t('dataRecovery.itemDirections', { kind: label('kind', item.kind), key: item.key }) }}</legend>
                          <label class="direction-option" :class="{ 'direction-option--active': !selected.has(item.id) }">
                            <input type="radio" class="radio radio-xs" :name="item.id" value="skip"
                              :checked="!selected.has(item.id)" @change="emit('choose', item)">
                            <span>{{ t(item.receiptState === 'conflict' ? 'dataRecovery.receipt.noChoice' : 'dataRecovery.skip') }}</span>
                          </label>
                          <label v-for="action in available(item)" :key="action" class="direction-option"
                            :class="{
                              'direction-option--active': selected.get(item.id) === action && action === 'keep',
                              'direction-option--restore': selected.get(item.id) === action && action === 'restore',
                              'direction-option--accept': selected.get(item.id) === action && action === 'accept',
                            }">
                            <input type="radio" class="radio radio-xs"
                              :class="action === 'restore' ? 'radio-primary' : action === 'accept' ? 'radio-warning' : undefined"
                              :name="item.id" :value="action" :checked="selected.get(item.id) === action"
                              :aria-describedby="action === 'restore' && publicOnlyRestore(item) ? `metadata-public-only-${item.id}` : undefined"
                              @change="emit('choose', item, action)">
                            <span>{{ directionLabel(item, action) }}</span>
                          </label>
                        </fieldset>
                        <div v-else-if="componentSection(item)" class="component-actions">
                          <button type="button" class="btn btn-xs" :disabled="occupied" @click="emit('recheck')">
                            {{ t('dataRecovery.check') }}
                          </button>
                          <NuxtLink v-if="!occupied" class="btn btn-xs link-btn"
                            :to="{ name: 'settings', query: { section: componentSection(item) } }">
                            {{ t(`settings.navigation.${componentSection(item)}`) }}
                          </NuxtLink>
                          <button v-else type="button" class="btn btn-xs" disabled>
                            {{ t(`settings.navigation.${componentSection(item)}`) }}
                          </button>
                        </div>
                        <button v-else-if="needsOriginalGameSite(item)" class="btn btn-xs" type="button" :disabled="occupied"
                          @click="emit('recheck')">{{ t('dataRecovery.gameEvidence.recheck') }}</button>
                        <span v-else-if="browserSourceDigest(item)" class="detail-line detail-line--note">
                          {{ t('dataRecovery.browserSource.noDirection') }}
                        </span>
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

    <div v-if="mixedLayout || incompleteReceiptGroup || (!report.pending && actionableCount > 0)" class="section-footer">
      <p v-if="mixedLayout" class="alert alert-soft alert-warning footer-alert" role="status">
        {{ t('dataRecovery.separateLayout') }}
      </p>
      <p v-if="incompleteReceiptGroup" id="metadata-receipt-incomplete" class="alert alert-soft alert-warning footer-alert" role="status">
        {{ t('dataRecovery.receipt.incomplete') }}
      </p>
      <div v-if="!report.pending && actionableCount > 0" class="footer-actions">
        <span v-if="selected.size > 0" class="footer-count tabular-nums">
          {{ t('dataRecovery.group.selected', { n: selected.size }) }}
        </span>
        <button id="metadata-plan" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
          :disabled="!canPlan" @click="emit('openConfirm', 'plan')">
          {{ t('dataRecovery.plan') }}
        </button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.protection-panel {
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.section-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  padding: 0.75rem var(--group-inset);
  background: color-mix(in srgb, var(--color-base-200) 50%, var(--appearance-card));
}

.section-head__title,
.section-head__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.section-title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
}

.section-head .badge-ghost {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
  color: var(--appearance-muted);
}

.filter-bar {
  display: inline-flex;
  align-items: center;
  gap: 0.125rem;
  padding: 0.125rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
}

.filter-tab {
  padding: 0.1875rem 0.5625rem;
  border: 0;
  border-radius: calc(var(--radius-field) - 0.125rem);
  background: transparent;
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 500;
  transition: background-color 0.12s, color 0.12s;
}

.filter-tab:hover {
  color: var(--text);
  background: var(--hover);
}

.filter-tab--active {
  background: var(--selected);
  color: var(--appearance-accent);
  font-weight: 600;
}

.empty-state {
  padding: 1.25rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  text-align: center;
}

.recovery-groups {
  display: grid;
  min-inline-size: 0;
  border-block-start: 1px solid var(--appearance-border);
}

.recovery-group {
  min-inline-size: 0;
}

.recovery-group + .recovery-group {
  border-block-start: 1px solid var(--appearance-border);
}

.recovery-group--attention > .recovery-group__trigger {
  box-shadow: inset 3px 0 0 var(--color-warning);
}

.recovery-group__trigger {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  inline-size: 100%;
  padding: 0.6875rem var(--group-inset);
  border: 0;
  background: transparent;
  color: var(--text);
  text-align: start;
  transition: background-color 0.12s;
}

.recovery-group__trigger:hover {
  background: var(--hover);
}

.recovery-group__main {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  min-inline-size: 0;
  flex: 1 1 14rem;
}

.recovery-group__icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 1.75rem;
  block-size: 1.75rem;
  border-radius: 0.4375rem;
}

.recovery-group__icon--warn {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.recovery-group__icon--ok {
  background: color-mix(in srgb, var(--color-success) 14%, transparent);
  color: var(--color-success);
}

.recovery-group__icon--info {
  background: color-mix(in srgb, var(--color-info) 15%, transparent);
  color: var(--color-info);
}

.recovery-group__icon--muted {
  background: var(--color-base-200);
  color: var(--appearance-muted);
}

.recovery-group__labels {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.125rem 0.625rem;
  min-inline-size: 0;
}

.recovery-group__title {
  font-size: 0.875rem;
  font-weight: 600;
}

.recovery-group__sub {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.recovery-group__meta,
.kind-cluster__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem;
  margin-inline-start: auto;
}

.count-pill {
  min-inline-size: 1.375rem;
  padding: 0 0.375rem;
  border-radius: 999px;
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
  line-height: 1.35rem;
  text-align: center;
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
  min-inline-size: 0;
  border-block-start: 1px solid var(--appearance-border);
  background: color-mix(in srgb, var(--color-base-200) 28%, var(--appearance-card));
}

.kind-cluster {
  min-inline-size: 0;
}

.kind-cluster + .kind-cluster {
  border-block-start: 1px solid var(--appearance-border);
}

.kind-cluster__trigger {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  inline-size: 100%;
  padding: 0.5rem var(--group-inset);
  padding-inline-start: calc(var(--group-inset) + 0.5rem);
  border: 0;
  background: transparent;
  color: var(--text);
  text-align: start;
  transition: background-color 0.12s;
}

.kind-cluster__trigger:hover {
  background: var(--hover);
}

.kind-cluster__main {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  min-inline-size: 0;
}

.kind-cluster__title {
  font-size: 0.8125rem;
  font-weight: 600;
}

.table-panel {
  min-inline-size: 0;
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-100);
}

.table-scroll {
  min-inline-size: 0;
  max-inline-size: 100%;
  overflow-x: auto;
  scrollbar-width: thin;
}

.recovery-table {
  inline-size: 100%;
}

.recovery-table :where(th, td) {
  padding: 0.5625rem 0.75rem;
  vertical-align: top;
  text-align: start;
}

.recovery-table tr > :first-child {
  padding-inline-start: calc(var(--group-inset) + 0.5rem);
}

.recovery-table tr > :last-child {
  padding-inline-end: var(--group-inset);
}

.recovery-table thead tr {
  background: color-mix(in srgb, var(--color-base-200) 55%, var(--color-base-100));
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

.recovery-table tbody tr:focus {
  outline: 2px solid var(--focus);
  outline-offset: -2px;
}

.recovery-table tbody tr.row--attention {
  box-shadow: inset 3px 0 0 var(--color-warning);
}

.recovery-table tbody tr.row--selected {
  background: color-mix(in srgb, var(--appearance-accent) 6%, transparent);
}

.item-cell {
  min-inline-size: 11.5rem;
  inline-size: 26%;
}

.item-identity {
  display: grid;
  justify-items: start;
  gap: 0.25rem;
}

.item-subrow {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.3125rem;
}

.item-kind {
  font-size: 0.8125rem;
  font-weight: 600;
  line-height: 1.35;
}

.item-key {
  padding: 0.0625rem 0.375rem;
  border-radius: 0.25rem;
  background: var(--color-base-200);
  color: var(--text);
  font: 0.75rem/1.35 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.state-cell {
  white-space: nowrap;
  inline-size: 16%;
}

.state-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.375rem;
}

.receipt-tag {
  margin-block-start: 0.25rem;
}

.details-cell {
  min-inline-size: 12rem;
  overflow-wrap: anywhere;
}

.detail-stack {
  display: grid;
  gap: 0.25rem;
  font-size: 0.8125rem;
  line-height: 1.45;
}

.detail-line { color: var(--text); }
.detail-line--warn { color: var(--color-warning); }
.detail-line--note { color: var(--appearance-muted); }
.detail-line--muted { color: var(--appearance-muted); font-size: 0.75rem; }
.detail-code { font: 0.75rem/1.4 ui-monospace, monospace; }
.muted-dash { color: var(--appearance-muted); }

.directions-cell {
  min-inline-size: 11.5rem;
  inline-size: 23%;
}

.direction-group,
.component-actions {
  display: grid;
  gap: 0.25rem;
  min-inline-size: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

.component-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
}

.link-btn {
  text-decoration: none;
}

.direction-option {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  padding: 0.25rem 0.5rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
  color: var(--text);
  font-size: 0.75rem;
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

.section-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 1rem;
  padding: 0.75rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
  background: color-mix(in srgb, var(--color-base-200) 40%, var(--appearance-card));
}

.footer-alert {
  flex: 1 1 18rem;
  font-size: 0.8125rem;
}

.footer-actions {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  margin-inline-start: auto;
}

.footer-count {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.tabular-nums { font-variant-numeric: tabular-nums; }
.badge { white-space: nowrap; }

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

@media (prefers-reduced-motion: reduce) {
  .filter-tab,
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
