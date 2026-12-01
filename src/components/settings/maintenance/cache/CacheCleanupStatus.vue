<script setup lang="ts">
import { storeToRefs } from 'pinia'
import 'daisyui/components/progress.css'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'
import CacheCleanupDetails from './CacheCleanupDetails.vue'

const t = useUiText()
const store = useCacheManagementStore()
const props = defineProps<{ background?: boolean }>()
const { cleanup, cleaning, automatic, automaticCleanup } = storeToRefs(store)
const report = computed(() => props.background ? automaticCleanup.value : cleanup.value)
const running = computed(() => props.background ? automatic.value?.phase === 'cleaning' : cleaning.value)
const counts = [
  { key: 'deleted', label: 'cache.cleanup.deletedCount' }, { key: 'skipped', label: 'cache.cleanup.skippedCount' }, { key: 'failed', label: 'cache.cleanup.failedCount' },
] as const
</script>

<template>
  <section v-if="report || running" class="cleanup" :aria-label="t(background ? 'cache.cleanup.backgroundProgress' : 'cache.cleanup.progress')">
    <div class="cleanup-summary" role="status">
      <strong v-if="!background && running">{{ t('cache.cleanup.cleaning') }}</strong>
      <template v-if="report">
        <p>{{ t('cache.cleanup.processedCount', { done: report.processed, total: report.total }) }}</p>
        <ul>
          <li v-for="entry in counts" :key="entry.key">{{ t(entry.label, { n: report[entry.key] }) }}</li>
        </ul>
      </template>
    </div>
    <!-- 接到宿主的候选总数以前使用不定进度，避免填入虚构的百分比。 -->
    <progress v-if="running" class="progress progress-primary" :aria-label="t(background ? 'cache.cleanup.backgroundProgress' : 'cache.cleanup.progress')"
      :value="report?.total ? report.processed : undefined" :max="report?.total || undefined" />
    <CacheCleanupDetails v-if="report" :key="report.operationId" :status="report" />
  </section>
</template>

<style scoped>
.cleanup { display: grid; gap: 0.5rem; border-block-start: 1px solid var(--appearance-border); padding-block-start: 0.5rem; }
.cleanup-summary { display: flex; align-items: baseline; flex-wrap: wrap; gap: 0.25rem 0.75rem; }
.cleanup-summary ul { display: flex; flex-wrap: wrap; gap: 0.25rem 0.75rem; padding: 0; list-style: none; }
.cleanup-summary p, .cleanup-summary ul { color: var(--appearance-muted); font-size: 0.8125rem; }
.cleanup .progress { inline-size: 100%; }
</style>
