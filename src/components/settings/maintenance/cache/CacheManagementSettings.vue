<script setup lang="ts">
import { storeToRefs } from 'pinia'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/progress.css'
import 'daisyui/components/stat.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import { cachePortion, cacheScopeLabel, cacheSources, formatCacheBytes, type CacheSource } from '@/features/storage/cache'
import { showNotification } from '@/features/feedback/notifications'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'
import CacheCapacityStatus from './CacheCapacityStatus.vue'
import CacheScanResults from './CacheScanResults.vue'
import CachePolicySettings from './CachePolicySettings.vue'

const t = useUiText()
const bridge = import.meta.client ? window.ssmt4Desktop?.cache : undefined
const store = useCacheManagementStore()
const { summary, phase, busy, canCleanSafe, cleaning, source } = storeToRefs(store)

const visible = ref(false)
const title = () => t('cache.title')
useFeedbackNotice(() => store.readFailure ? {
  type: 'error', title: title(), text: store.readFailure.text, windowScope: true,
  action: { label: t('cache.retry'), run: () => store.readFailure?.retry(), disabled: () => busy.value },
} : undefined)
useFeedbackNotice(() => store.cleanupFailure ? {
  type: 'error', title: title(), text: store.cleanupFailure, windowScope: true,
  action: { label: t('cache.cleanup.retryProgress'), run: store.retryCleanup, disabled: () => !store.canRetryCleanup },
} : undefined)
useFeedbackNotice(() => {
  if (!visible.value) return
  const failures = [store.automaticFailure, store.automaticCleanupFailure].filter(Boolean)
  if (failures.length) return {
    type: 'error', title: title(), text: failures.join('\n'), windowScope: true,
    action: { label: t('cache.retry'), run: store.retryAutomaticStatus, disabled: () => busy.value },
  }
})
const cards = [
  { key: 'allocated', label: 'cache.summary.allocated' }, { key: 'safe', label: 'cache.state.safe' },
  { key: 'inUse', label: 'cache.state.inUse' }, { key: 'unknown', label: 'cache.state.unknown' },
] as const

// 未扫时没有小计，部分结果只计入能够确认的字节。
const categories = Object.keys(cacheSources) as CacheSource[]
const sources = computed(() => categories.map(id => {
  const size = summary.value?.sources.find(source => source.source === id)
  return { id, label: cacheSources[id], size }
}))
// 左侧进度条以已分类的占用为分母，不随右侧切换范围而重算。
const classifiedBytes = computed(() =>
  (summary.value?.sources ?? []).reduce((sum, entry) => sum + BigInt(entry.allocated), 0n).toString())
const amount = (bytes?: string) => bytes === undefined ? '—' : formatCacheBytes(bytes)
const fileCount = (count: number) => t('cache.fileCount', { n: count })

function updateVisibility() {
  visible.value = Boolean(bridge) && document.visibilityState === 'visible'
  store.setCachePageVisible(visible.value)
}
useInitialPageLoad(() => Boolean(bridge) && phase.value === 'scanning' && !summary.value)
onMounted(() => {
  if (!bridge) {
    showNotification('info', title(), t('cache.desktopOnly'))
    return
  }
  document.addEventListener('visibilitychange', updateVisibility)
  updateVisibility()
})
onBeforeUnmount(() => {
  document.removeEventListener('visibilitychange', updateVisibility)
  store.setCachePageVisible(false)
})
</script>

<template>
  <SettingsForm class="maintenance-settings cache-settings" :title="t('cache.title')"
    :subtitle="t('cache.summary.help')">
    <template v-if="bridge" #action>
      <div class="cache-actions">
        <button type="button" class="btn btn-sm" :disabled="busy" @click="store.scan()">
          <AppIcon name="refresh" />{{ t(phase === 'scanning' ? 'cache.scan.scanning' : 'cache.scan.action') }}
        </button>
        <button type="button" class="btn btn-sm btn-primary" :disabled="!canCleanSafe" @click="store.cleanSafe()">
          {{ t(cleaning ? 'cache.cleanup.cleaning' : 'cache.cleanup.safe') }}
        </button>
      </div>
    </template>

    <template v-if="bridge">
      <section class="cache-summary" :aria-label="t('cache.summary.title')">
        <div v-for="card in cards" :key="card.key" class="card card-border stat" :data-kind="card.key">
          <div class="stat-title">{{ t(card.label) }}</div>
          <div class="stat-value">{{ amount(summary?.[card.key]) }}</div>
          <div class="stat-desc" v-if="card.key === 'allocated'">
            {{ summary ? fileCount(summary.files) : t('cache.scan.unscanned') }}
          </div>
          <div v-else-if="card.key === 'safe'" class="stat-desc">
            <template v-if="summary">{{ t('cache.summary.cleanableCount', { n: summary.safeItems }) }} · </template>
            {{ t('cache.state.retained') }} {{ amount(summary?.retained) }}
          </div>
          <div v-else-if="card.key === 'inUse'" class="stat-desc">
            {{ t('cache.state.recoveryRequired') }} {{ amount(summary?.recoveryRequired) }}
          </div>
          <div v-else class="stat-desc">{{ t('cache.summary.unknownHelp') }}</div>
        </div>
      </section>
      <CacheCapacityStatus />

      <div class="cache-panels">
        <section class="card card-border cache-panel" aria-labelledby="cache-categories">
          <div class="card-body">
            <h3 id="cache-categories" class="card-title">{{ t('cache.summary.categories') }}</h3>
            <ul class="cache-categories">
              <li>
                <button type="button" class="btn category-button" :class="source ? 'btn-ghost' : 'btn-primary btn-soft'"
                  :aria-pressed="!source" :disabled="busy" @click="store.setSource()">
                  {{ t(cacheScopeLabel()) }}
                </button>
              </li>
              <li v-for="entry in sources" :key="entry.id">
                <button type="button" class="btn category-button" :class="source === entry.id ? 'btn-primary btn-soft' : 'btn-ghost'"
                  :aria-pressed="source === entry.id" :disabled="busy" @click="store.setSource(entry.id)">
                  <span class="category-line">
                    <span>{{ t(entry.label) }} <small v-if="entry.size">{{ fileCount(entry.size.files) }}</small></span>
                    <strong>{{ amount(entry.size?.allocated) }}</strong>
                  </span>
                  <progress v-if="entry.size" class="progress progress-primary" max="100" aria-hidden="true"
                    :value="cachePortion(entry.size.allocated, classifiedBytes)" />
                  <span v-else class="category-track" aria-hidden="true" />
                </button>
              </li>
            </ul>
          </div>
        </section>
        <CacheScanResults />
      </div>
      <CachePolicySettings :bridge="bridge" />
    </template>
  </SettingsForm>
</template>

<style scoped>
.cache-actions { display: flex; flex-wrap: wrap; gap: 0.5rem; }
.cache-summary { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 0.75rem; }
.cache-summary .stat, .cache-panel { background: var(--appearance-card); border-color: var(--appearance-border); }
.cache-summary .stat { min-inline-size: 0; padding: 0.9rem 1rem; }
.stat-title, .stat-desc { color: var(--appearance-muted); white-space: normal; }
.stat-value { font-size: clamp(1.45rem, 2.6cqi, 2rem); font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
[data-kind='safe'] .stat-value { color: var(--color-success); }
[data-kind='inUse'] .stat-value { color: var(--color-info); }
[data-kind='unknown'] .stat-value { color: var(--appearance-muted); }
/* 分类与扫描项目占满页面剩余高度：扫描结果区随窗口伸展，底部不留空白。 */
.cache-panels { display: grid; grid-template-columns: minmax(12rem, 1fr) minmax(0, 2.5fr); gap: 0.875rem; flex: 1; min-block-size: 0; }
.cache-panels > .cache-panel, .cache-panels > :deep(.results) { min-block-size: 0; }
.cache-panel { display: flex; flex-direction: column; }
.cache-panel .card-body { flex: 1; }
.card-body { padding: 1rem; }
.card-title { margin: 0; font-size: 1rem; }
.cache-categories { display: grid; gap: 0.25rem; margin: 0.5rem 0 0; padding: 0; list-style: none; }
.category-button { display: block; inline-size: 100%; block-size: auto; padding: 0.5rem; text-align: start; white-space: normal; }
.category-line { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 0.25rem 0.5rem; }
.category-line small { color: var(--appearance-muted); }
.category-line strong { white-space: nowrap; font-variant-numeric: tabular-nums; }
.category-track, .category-line + .progress { display: block; inline-size: 100%; block-size: 0.25rem; margin-block-start: 0.4rem; }
.category-track { border-radius: var(--radius-box); background: var(--color-base-300); }
@container (max-width: 51rem) {
  .cache-panels { grid-template-columns: minmax(0, 1fr); }
  .cache-summary { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@container (max-width: 22rem) {
  .cache-summary { grid-template-columns: minmax(0, 1fr); }
}
</style>
