<script setup lang="ts">
import { storeToRefs } from 'pinia'
import 'daisyui/components/badge.css'
import 'daisyui/components/card.css'
import { cacheSources, formatCacheBytes, type CacheCapacityReason } from '@/features/storage/cache'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'
import CacheCleanupStatus from './CacheCleanupStatus.vue'

const { summary, phase, automatic } = storeToRefs(useCacheManagementStore())
const t = useUiText()
const capacity = computed(() => summary.value?.capacity)
const reasons: Record<CacheCapacityReason, string> = {
  Safe: 'cache.capacity.safeRemain', Retained: 'cache.state.retained', InUse: 'cache.state.inUse',
  RecoveryRequired: 'cache.state.recoveryRequired', Unknown: 'cache.state.unknown', Partial: 'cache.capacity.partial',
}
const activeLabels = { idle: 'cache.automatic.idle', scanning: 'cache.automatic.scanning', cleaning: 'cache.automatic.cleaning' } as const
const activity = computed(() => {
  const phase = automatic.value?.phase
  return phase && phase !== 'complete' && phase !== 'failed' ? activeLabels[phase] : undefined
})
const triggerText = computed(() => automatic.value?.triggers
  .map(trigger => t(trigger === 'startup' ? 'cache.automatic.startup' : cacheSources[trigger])).join(' · '))
</script>

<template>
  <section v-if="capacity || (automatic?.enabled && (activity || triggerText || automatic.cleanId))"
    class="card card-border capacity" :aria-label="t('cache.capacity.title')">
    <div class="card-body">
      <dl v-if="capacity" class="totals">
        <div><dt>{{ t('cache.capacity.limit') }}</dt><dd>{{ formatCacheBytes(capacity.limit) }}</dd></div>
        <div><dt>{{ t(phase === 'partial' ? 'cache.capacity.confirmedOver' : 'cache.capacity.over') }}</dt>
          <dd :class="{ over: capacity.over !== '0' }">{{ formatCacheBytes(capacity.over) }}</dd></div>
        <div><dt>{{ t('cache.capacity.protected') }}</dt><dd>{{ formatCacheBytes(capacity.protected) }}</dd></div>
      </dl>
      <div v-if="capacity?.reasons.length" class="reason-line">
        <span v-if="capacity.over !== '0'">{{ t('cache.capacity.reasons') }}</span>
        <ul>
          <li v-for="reason in capacity.reasons" :key="reason" class="badge badge-sm badge-soft">{{ t(reasons[reason]) }}</li>
        </ul>
      </div>
      <!-- 后台状态来自独立回执，准备或空闲状态不能替代尚未扫描的盘点结果。 -->
      <div v-if="automatic?.enabled && (activity || triggerText)" class="automatic" role="status">
        <p v-if="activity">{{ t(activity) }}</p>
        <p v-if="triggerText" class="muted">{{ t('cache.automatic.triggers', { sources: triggerText }) }}</p>
      </div>
      <CacheCleanupStatus v-if="automatic?.cleanId" background />
    </div>
  </section>
</template>

<style scoped>
.capacity { background: var(--appearance-card); border-color: var(--appearance-border); }
.card-body { padding: 0.75rem 1rem; gap: 0.485rem; }
.totals, .reason-line, .reason-line ul { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.375rem 1.25rem; }
.totals, .reason-line ul { padding: 0; margin: 0; }
.totals div { display: flex; align-items: baseline; gap: 0.5rem; }
.totals dd { margin: 0; font-weight: 600; font-variant-numeric: tabular-nums; }
.totals dt, .reason-line, .automatic, .muted { color: var(--appearance-muted); font-size: 0.8125rem; }
.totals .over { color: var(--color-warning); }
.reason-line ul { list-style: none; gap: 0.375rem; }
.automatic { display: flex; align-items: baseline; flex-wrap: wrap; gap: 0.25rem 0.55rem; }
</style>
