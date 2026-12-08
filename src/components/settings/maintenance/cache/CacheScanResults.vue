<script setup lang="ts">
import { storeToRefs } from 'pinia'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/checkbox.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/table.css'
import 'daisyui/utilities/join.css'
import { cacheScopeLabel, formatCacheBytes, type CacheItem } from '@/features/storage/cache'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'
import CacheCleanupActions from './CacheCleanupActions.vue'
import CacheCleanupStatus from './CacheCleanupStatus.vue'
import CacheScanEntry from './CacheScanEntry.vue'

const t = useUiText()
const store = useCacheManagementStore()
const { phase, status, summary, page, offset, busy, cleanup, source } = storeToRefs(store)
const pageSize = 50
const pageText = computed(() => {
  const current = Math.floor(offset.value / pageSize) + 1
  const count = Math.ceil((summary.value?.displayRows ?? 0) / pageSize)
  return t('cache.pageNumber', { page: current, total: count })
})

// 按本页的连续分组展示；跨页的组保留宿主给出的完整文件数和字节数。
const groups = computed(() => {
  const known = new Map<string, { entry: CacheItem, rows: CacheItem[] }>()
  for (const item of page.value?.items ?? []) {
    const group = known.get(item.groupId)
    if (group) group.rows.push(item)
    else known.set(item.groupId, { entry: item, rows: [item] })
  }
  return [...known.values()]
})
const fileCount = (count: number) => t('cache.fileCount', { n: count })
</script>

<template>
  <section class="card card-border results" aria-labelledby="cache-results-title">
    <div class="card-body">
      <header>
        <div>
          <h3 id="cache-results-title" class="card-title">{{ t('cache.scan.items') }} · {{ t(cacheScopeLabel(source)) }}</h3>
          <p v-if="summary" class="muted">{{ fileCount(summary.files) }}</p>
        </div>
        <CacheCleanupActions />
      </header>

      <CacheCleanupStatus />

      <!-- 扫描进度和盘点行留在本区，结果通知由 store 发布。 -->
      <div v-if="phase === 'unscanned'" class="empty" role="status">
        <strong>{{ t('cache.scan.unscanned') }}</strong>
        <span class="muted">{{ t('cache.scan.help') }}</span>
      </div>
      <div v-else-if="phase === 'scanning'" class="empty" role="status">
        <span class="loading loading-spinner loading-sm" aria-hidden="true" />
        <strong>{{ t(cleanup?.rescanId ? 'cache.scan.rescanning' : 'cache.scan.scanning') }}</strong>
        <span v-if="status" class="muted">{{ t('cache.scan.checkedDirectories', { n: status.processed }) }}</span>
      </div>
      <template v-else-if="summary">
        <div v-if="summary.items" class="results-table" role="region" :aria-label="t('cache.scan.itemList')" :aria-busy="busy" tabindex="0">
          <table class="table table-sm">
            <thead>
              <tr>
                <th scope="col">{{ t('cache.scan.selectedColumn') }}</th><th scope="col">{{ t('cache.scan.itemColumn') }}</th>
                <th scope="col">{{ t('cache.scan.stateColumn') }}</th><th scope="col">{{ t('cache.scan.allocatedColumn') }}</th>
              </tr>
            </thead>
            <tbody v-for="group in groups" :key="group.entry.groupId">
              <tr class="group">
                <th colspan="4" scope="rowgroup">
                  <bdi>{{ group.entry.source === null ? t('cache.scan.unknownOwner') : group.entry.label }}</bdi>
                  <small v-if="group.entry.taskId">{{ t('cache.task') }} <bdi>{{ group.entry.taskId }}</bdi></small>
                  <small>{{ fileCount(group.entry.groupFiles) }} · {{ formatCacheBytes(group.entry.groupAllocated) }}</small>
                </th>
              </tr>
              <CacheScanEntry v-for="item in group.rows" :key="item.id" :item="item" />
            </tbody>
          </table>
        </div>
        <nav v-if="page && summary.displayRows > pageSize" class="pages" :aria-label="t('cache.scan.pagination')">
          <span role="status">{{ pageText }}</span>
          <div class="join">
            <button type="button" class="btn btn-sm join-item" :disabled="busy || offset === 0"
              @click="store.readPage(Math.max(0, offset - pageSize))">{{ t('cache.previousPage') }}</button>
            <button type="button" class="btn btn-sm join-item" :disabled="busy || page.next === null"
              @click="store.readPage(page.next)">{{ t('cache.nextPage') }}</button>
          </div>
        </nav>
        <div class="estimate">
          <span>{{ t('cache.summary.estimate') }} <strong>{{ formatCacheBytes(summary.estimated) }}</strong></span>
          <span>{{ t('cache.sharedBlocks') }} <strong>{{ formatCacheBytes(summary.shared) }}</strong></span>
          <p class="muted">{{ t('cache.summary.estimateHelp') }}</p>
        </div>
      </template>
    </div>
  </section>
</template>

<style scoped>
.results { display: flex; flex-direction: column; min-inline-size: 0; background: var(--appearance-card); border-color: var(--appearance-border); }
/* 卡片撑满网格行高，内容区吸收剩余高度；表格在卡片内滚动而不是把卡片撑高。 */
.card-body { flex: 1; min-block-size: 0; padding: 1rem; gap: 0.625rem; }
header, .pages, .estimate { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem 0.9rem; }
header, .pages { justify-content: space-between; }
.card-title { margin: 0; font-size: 1rem; }
.muted { color: var(--appearance-muted); font-size: 0.8125rem; }
.empty { flex: 1; min-block-size: 10rem; display: grid; place-content: center; justify-items: center; gap: 0.4rem; text-align: center; }
.results-table { flex: 1; min-block-size: 0; overflow: auto; }
.table { min-inline-size: 31rem; }
.table thead th { color: var(--appearance-muted); }
.group { background: var(--color-base-200); }
.group small { margin-inline-start: 0.5rem; color: var(--appearance-muted); }
.estimate { border-block-start: 1px solid var(--appearance-border); padding-block-start: 0.625rem; }
.estimate p { flex-basis: 100%; }
</style>
