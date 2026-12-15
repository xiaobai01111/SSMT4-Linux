<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/status.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataStatus } from '@/desktop/bridge'
import type { ConsistencyState, RecoveryHealthSummary } from '../recoveryGroups'

const props = defineProps<{
  report: MetadataStatus
  summary: RecoveryHealthSummary
  temporaryProfile: boolean
  databaseUnavailable: boolean
  browserSourceCount: number
  browserSourceCheckCount: number
  occupied: boolean
  label: (group: string, value: string) => string
  formatDate: (time: number | null | undefined) => string
}>()
const emit = defineEmits<{ recheck: [] }>()

const t = useUiText()

// 一致性状态映射柔和色标，避免用绿色掩盖未核验或待确认状态。
const consistencyStyle: Record<ConsistencyState, { panel: string, badge: string, dot: string }> = {
  healthy: { panel: 'health-top--ok', badge: 'badge-success', dot: 'status-success' },
  attention: { panel: 'health-top--warn', badge: 'badge-warning', dot: 'status-warning' },
  waiting: { panel: 'health-top--info', badge: 'badge-info', dot: 'status-info' },
  pendingPlan: { panel: 'health-top--warn', badge: 'badge-warning', dot: 'status-warning' },
  partialPrivate: { panel: 'health-top--warn', badge: 'badge-warning', dot: 'status-warning' },
  empty: { panel: 'health-top--muted', badge: 'badge-ghost', dot: 'status-neutral' },
}

const currentStyle = computed(() => consistencyStyle[props.summary.consistency])
// 独立的启动故障仍显示警告，不改写后端的恢复模式。
const displayMode = computed(() => props.report.startupNotices?.length ? 'recovery' : props.report.mode)

const sessionText = computed(() => {
  if (props.report.interrupted == null) return t('dataRecovery.notRecorded')
  return t(props.report.interrupted ? 'dataRecovery.interrupted' : 'dataRecovery.notInterrupted')
})

const runtimeRestriction = computed(() => {
  if (props.temporaryProfile) return t('dataRecovery.center.overview.runtimeTemporaryProfile')
  if (props.databaseUnavailable) return t('dataRecovery.center.overview.runtimeDatabaseUnavailable')
  return undefined
})

const latestCheckSourceText = computed(() => {
  if (props.summary.latestCheckSource === 'started') return t('dataRecovery.center.overview.metric.fromStarted')
  if (props.summary.latestCheckSource === 'closed') return t('dataRecovery.center.overview.metric.fromClosed')
  return undefined
})
</script>

<template>
  <section class="health-panel" aria-labelledby="recovery-overview-heading">
    <div class="health-top" :class="currentStyle.panel">
      <div class="health-lead">
        <span class="health-lead__icon" aria-hidden="true">
          <AppIcon :name="summary.consistency === 'waiting' ? 'refresh' : 'shield'" />
        </span>
        <div class="health-lead__copy">
          <div class="health-lead__title-row">
            <span class="health-lead__kicker">{{ t('dataRecovery.center.overview.consistencyLabel') }}</span>
            <h3 id="recovery-overview-heading" class="health-lead__title">
              {{ t(`dataRecovery.center.overview.consistency.${summary.consistency}`) }}
            </h3>
          </div>
          <p v-if="summary.consistency !== 'waiting' || summary.waitingCount > browserSourceCount + browserSourceCheckCount" class="health-lead__summary">
            {{ t(`dataRecovery.center.overview.summary.${summary.consistency}`) }}
          </p>
          <div v-if="browserSourceCount" id="metadata-browser-sources" class="health-lead__summary">
            <span role="status">{{ t('dataRecovery.center.overview.browserSourcesPending', { n: browserSourceCount }) }}</span>
            <button type="button" class="btn btn-xs" :disabled="occupied" @click="emit('recheck')">{{ t('dataRecovery.check') }}</button>
          </div>
          <p v-if="browserSourceCheckCount" class="health-lead__summary">
            {{ t('dataRecovery.browserSource.waiting', { n: browserSourceCheckCount }) }}
          </p>
          <p v-if="runtimeRestriction" class="health-lead__restriction">
            {{ runtimeRestriction }}
          </p>
        </div>
      </div>

      <!-- 运行模式与上次会话保持在 overview-stats 前两位，与左侧数据一致性明确分离。 -->
      <dl class="overview-stats">
        <div class="overview-stat">
          <dt class="overview-label">{{ t('dataRecovery.center.overview.runtimeMode') }}</dt>
          <dd class="overview-value">
            <span class="status status-sm"
              :class="displayMode === 'recovery' || temporaryProfile || databaseUnavailable ? 'status-warning' : summary.waitingCount ? 'status-info' : 'status-success'"
              aria-hidden="true" />
            <span>{{ label('mode', displayMode) }}</span>
          </dd>
        </div>

        <div class="overview-stat">
          <dt class="overview-label">{{ t('dataRecovery.lastSession') }}</dt>
          <dd class="overview-value">
            <span class="status status-sm"
              :class="report.interrupted == null ? 'status-neutral' : report.interrupted ? 'status-error' : 'status-success'"
              aria-hidden="true" />
            <span>{{ sessionText }}</span>
          </dd>
        </div>
      </dl>
    </div>

    <dl class="health-kpis">
      <div class="health-kpi">
        <dt class="kpi-label">{{ t('dataRecovery.center.overview.metric.protected') }}</dt>
        <dd class="kpi-line">
          <strong class="kpi-value tabular-nums">{{ summary.protectedCount }}</strong>
          <span v-if="summary.excludedCount" class="kpi-sub">
            {{ t('dataRecovery.center.overview.metric.excludedNote', { n: summary.excludedCount }) }}
          </span>
        </dd>
      </div>

      <div class="health-kpi">
        <dt class="kpi-label">{{ t('dataRecovery.center.overview.metric.consistent') }}</dt>
        <dd class="kpi-line">
          <strong class="kpi-value tabular-nums" :class="{ 'kpi-value--ok': summary.consistentCount > 0 }">
            {{ summary.consistentCount }}
          </strong>
        </dd>
      </div>

      <div class="health-kpi">
        <dt class="kpi-label">{{ t('dataRecovery.center.overview.metric.attention') }}</dt>
        <dd class="kpi-line">
          <strong class="kpi-value tabular-nums" :class="{ 'kpi-value--warn': summary.attentionCount > 0 }">
            {{ summary.attentionCount }}
          </strong>
          <span v-if="summary.waitingCount" class="kpi-sub kpi-sub--info">
            {{ t('dataRecovery.center.overview.metric.waitingNote', { n: summary.waitingCount }) }}
          </span>
        </dd>
      </div>

      <div class="health-kpi">
        <dt class="kpi-label">{{ t('dataRecovery.center.overview.metric.latestCheck') }}</dt>
        <dd class="kpi-line kpi-line--stack">
          <strong class="kpi-value kpi-value--time tabular-nums">{{ formatDate(summary.latestCheckAt) }}</strong>
          <span v-if="latestCheckSourceText" class="kpi-sub">{{ latestCheckSourceText }}</span>
        </dd>
      </div>
    </dl>
  </section>
</template>

<style scoped>
.health-panel {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.health-top {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.875rem 1.5rem;
  padding: 0.9375rem var(--group-inset);
  border-inline-start: 3px solid var(--appearance-border);
}

.health-top--ok {
  border-inline-start-color: var(--color-success);
  background: color-mix(in srgb, var(--color-success) 5%, var(--appearance-card));
}

.health-top--warn {
  border-inline-start-color: var(--color-warning);
  background: color-mix(in srgb, var(--color-warning) 6%, var(--appearance-card));
}

.health-top--info {
  border-inline-start-color: var(--color-info);
  background: color-mix(in srgb, var(--color-info) 5%, var(--appearance-card));
}

.health-top--muted {
  border-inline-start-color: var(--appearance-muted);
}

.health-lead {
  display: flex;
  align-items: flex-start;
  gap: 0.75rem;
  flex: 1 1 20rem;
  min-inline-size: 0;
}

.health-lead__icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.125rem;
  block-size: 2.125rem;
  border-radius: 0.5rem;
  background: var(--color-base-200);
  color: var(--appearance-accent);
}

.health-top--ok .health-lead__icon {
  background: color-mix(in srgb, var(--color-success) 14%, transparent);
  color: var(--color-success);
}

.health-top--warn .health-lead__icon {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.health-top--info .health-lead__icon {
  background: color-mix(in srgb, var(--color-info) 14%, transparent);
  color: var(--color-info);
}

.health-top--muted .health-lead__icon {
  color: var(--appearance-muted);
}

.health-lead__copy {
  display: grid;
  gap: 0.1875rem;
  min-inline-size: 0;
}

.health-lead__title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.4375rem;
}

.health-lead__kicker {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 500;
}

.health-lead__title {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
  line-height: 1.3;
}

.health-lead__summary {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.health-lead__restriction {
  color: var(--color-warning);
  font-size: 0.75rem;
  line-height: 1.4;
}

.overview-stats {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 0.625rem 1.5rem;
  margin: 0;
  padding-inline-start: 1.25rem;
  border-inline-start: 1px solid var(--appearance-border);
}

.overview-stat {
  display: grid;
  gap: 0.1875rem;
  min-inline-size: 0;
}

.overview-label,
.kpi-label {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 500;
}

.overview-value {
  display: inline-flex;
  align-items: center;
  gap: 0.4375rem;
  margin: 0;
  font-size: 0.875rem;
  font-weight: 600;
  line-height: 1.35;
}

.overview-value .status {
  flex: none;
}

.health-kpis {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 0.625rem 1.25rem;
  margin: 0;
  padding: 0.75rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
  background: color-mix(in srgb, var(--color-base-200) 45%, var(--appearance-card));
}

.health-kpi {
  display: grid;
  align-content: start;
  gap: 0.1875rem;
  min-inline-size: 0;
}

.kpi-line {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.125rem 0.5rem;
  margin: 0;
}

.kpi-line--stack {
  display: grid;
  gap: 0.0625rem;
}

.kpi-value {
  font-size: 1.25rem;
  font-weight: 700;
  line-height: 1.2;
}

.kpi-value--ok { color: var(--color-success); }
.kpi-value--warn { color: var(--color-warning); }

.kpi-value--time {
  font-size: 0.875rem;
  font-weight: 600;
  line-height: 1.4;
}

.kpi-sub {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  line-height: 1.35;
}

.kpi-sub--info {
  color: var(--color-info);
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

@container (max-width: 50rem) {
  .overview-stats {
    inline-size: 100%;
    padding-inline-start: 0;
    padding-block-start: 0.75rem;
    border-inline-start: 0;
    border-block-start: 1px solid var(--appearance-border);
  }

  .health-kpis {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@container (max-width: 26rem) {
  .health-kpis {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
