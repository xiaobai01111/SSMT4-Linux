<script setup lang="ts">
import { storeToRefs } from 'pinia'
import { useResourceCheckStore } from '@/stores/resourceCheck'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/progress.css'
import 'daisyui/components/stat.css'
import 'daisyui/components/table.css'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { showNotification } from '@/features/feedback/notifications'
import { resourceRows, rowSummary, statusKey, statusTone } from './resourceRows'

const t = useUiText()
const bridge = import.meta.client ? window.ssmt4Desktop?.resourceCheck : undefined
const store = useResourceCheckStore()
const { state, active, readFailure, comparison, finished, total, current } = storeToRefs(store)
const { run } = store
const resourceName = (name: string) => name === 'resource' ? t('resource.index') : name

// 正在同步的条目以实时进度为准，其余沿用清单比较结果。
const rows = computed(() => resourceRows(state.value, state.value?.preview ?? comparison.value, finished.value)
  .map(row => row.name === current.value ? { ...row, status: active.value ? 'syncing' as const : 'failed' as const } : row))
const summary = computed(() => rowSummary(rows.value))
const checked = computed(() => !!(state.value?.preview ?? comparison.value))

const applying = computed(() => finished.value.size === total.value ? 'resource.registering' : 'resource.applying')
useFeedbackNotice(() => readFailure.value ? {
  type: 'error', title: t('resource.title'), text: readFailure.value, windowScope: true,
  action: { label: t('resource.retry'), run: () => run('read'), disabled: () => !!active.value },
} : undefined)

const count = computed(() => {
  const done = finished.value.size
  return total.value === undefined ? t('resource.processedCount', { n: done }) : t('resource.processedTotal', { done, total: total.value })
})
onMounted(() => {
  if (bridge) void run('read')
  else showNotification('info', t('resource.title'), t('resource.desktopOnly'))
})
</script>

<template>
  <SettingsForm class="maintenance-settings resource-check" :title="t('resource.title')">
    <template v-if="bridge" #action>
      <div class="header-actions">
        <button type="button" class="btn btn-sm" :disabled="!!active" @click="run(state?.missing ? 'read' : 'check')">
          <AppIcon name="refresh" />{{ t(active === 'read' ? 'resource.loading' : active === 'check' ? 'resource.checking' :
            state?.missing ? 'resource.recheckDirectory' : 'resource.check') }}
        </button>
        <button v-if="!state?.missing" type="button" class="btn btn-sm btn-primary"
          :disabled="!!active || !state?.preview?.available" @click="run('apply')">
          <AppIcon name="download" />{{ t(active === 'apply' ? applying : 'resource.apply') }}
        </button>
        <!-- 目录丢失时只保留找回与全量拉取两条路径。 -->
        <button v-if="state?.missing" type="button" class="btn btn-sm btn-primary" :disabled="!!active || !state.sources.length" @click="run('restore')">
          <AppIcon name="download" />{{ t(active === 'restore' ? 'resource.restoring' : 'resource.restore') }}
        </button>
      </div>
    </template>
    <p v-if="bridge && state?.missing && state.directory" class="resource-directory">
      {{ t('resource.missing.directory') }} <code><bdi>{{ state.directory }}</bdi></code>
    </p>
    <template v-if="bridge && !state?.missing">
      <section class="card card-border overview" :aria-label="t('resource.title')">
        <div class="card-body">
          <div class="stats">
            <div class="stat">
              <div class="stat-title">{{ t('resource.items') }}</div>
              <div class="stat-value">{{ summary.total }}</div>
            </div>
            <div class="stat">
              <div class="stat-title">{{ t('resource.status.synced') }}</div>
              <div class="stat-value">{{ checked ? summary.synced : '—' }}</div>
            </div>
            <div class="stat">
              <div class="stat-title">{{ t('resource.status.pending') }}</div>
              <div class="stat-value" :class="{ pending: summary.pending }">{{ checked ? summary.pending : '—' }}</div>
            </div>
          </div>
          <div v-if="active === 'apply' || total !== undefined" class="overview-progress">
            <progress v-if="total !== undefined" class="progress progress-primary"
              :aria-label="t('resource.progress')" :value="finished.size" :max="total" />
            <span>{{ count }}</span>
            <bdi v-if="active === 'apply' && current">{{ resourceName(current) }}</bdi>
          </div>
        </div>
      </section>
      <AppearanceGroup v-if="state && rows.length" :title="t('resource.manifest')">
        <div class="manifest">
          <table class="table table-sm">
            <thead><tr><th>{{ t('resource.items') }}</th><th>{{ t('resource.localVersion') }}</th><th>{{ t('resource.remoteVersion') }}</th><th>{{ t('resource.syncStatus') }}</th></tr></thead>
            <tbody>
              <tr v-for="row in rows" :key="row.name">
                <th scope="row"><bdi>{{ resourceName(row.name) }}</bdi></th>
                <td>{{ row.local ?? '—' }}</td>
                <td>{{ row.remote ?? '—' }}</td>
                <td><span class="badge badge-sm badge-soft" :class="statusTone(row.status)">{{ t(statusKey[row.status]) }}</span></td>
              </tr>
            </tbody>
          </table>
        </div>
      </AppearanceGroup>
    </template>
  </SettingsForm>
</template>

<style scoped>
.header-actions { display: flex; flex-wrap: wrap; gap: 0.5rem; }
.resource-directory { overflow-wrap: anywhere; }
.overview { background: var(--appearance-card); border-color: var(--appearance-border); }
.overview .card-body { gap: 1rem; padding: 1.125rem var(--group-inset); }
.stats { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); border: 1px solid var(--appearance-border); }
.stat { padding: 0.75rem 1rem; }
.stat-value { font-size: 1.75rem; font-weight: 700; font-variant-numeric: tabular-nums; }
.stat-value.pending { color: var(--color-warning); }
.overview-progress { display: grid; gap: 0.375rem; color: var(--appearance-muted); font-variant-numeric: tabular-nums; }
.progress { width: 100%; }
.manifest { overflow-x: auto; margin-inline: calc(var(--group-inset) * -1); }
.table { width: 100%; }
.table :where(th, td) { padding-inline: var(--group-inset); text-align: start; }
.table thead th { color: var(--appearance-muted); white-space: nowrap; }
.table td { font-variant-numeric: tabular-nums; }
.table tbody tr:hover { background: var(--hover); }
.badge { white-space: nowrap; }
</style>
