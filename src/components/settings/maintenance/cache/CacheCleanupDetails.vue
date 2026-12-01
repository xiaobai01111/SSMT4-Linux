<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/table.css'
import 'daisyui/utilities/join.css'
import { cacheSources, cleanupIssueMessages, formatCleanupReason, type CacheCleanupOutcome, type CacheCleanupStatus } from '@/features/storage/cache'
import { cacheCleanupPageSize, useCacheCleanupPages } from '@/composables/settings/useCacheCleanupPages'

const props = defineProps<{ status: CacheCleanupStatus }>()
const t = useUiText()
const { expanded, result, loading, failure, change, queuePage } = useCacheCleanupPages(toRef(props, 'status'))
const outcomes: Record<CacheCleanupOutcome, { label: string, tone: string }> = {
  deleted: { label: 'cache.cleanup.deleted', tone: 'badge-success' }, skipped: { label: 'cache.cleanup.skipped', tone: 'badge-warning' },
  failed: { label: 'cache.cleanup.outcomeFailed', tone: 'badge-error' },
}
useFeedbackNotice(() => {
  if (!expanded.value) return
  if (!failure.value) {
    if (result.value && !result.value.items.length) return {
      type: 'info', title: t('cache.cleanup.details'), text: t('cache.cleanup.emptyDetails'),
    }
    return
  }
  const issues = cleanupIssueMessages(props.status, t, 'item')
  const summary = issues.length ? [t('cache.cleanup.knownIssues'), ...issues] : []
  if (issues.length && props.status.issueCount > props.status.issues.length) summary.push(t('cache.cleanup.partialIssues'))
  return {
    type: 'error', title: t('cache.cleanup.details'), text: [failure.value, ...summary].join('\n'), windowScope: true,
    action: { label: t('cache.retry'), run: queuePage, disabled: () => loading.value },
  }
})
const pageText = computed(() => {
  const current = result.value
  if (!current) return ''
  // IPC 页可能比上一条进度回执更新，至少使用已经可见的记录数计算页数。
  const rowsKnown = current.offset + current.items.length + Number(current.next !== null)
  const total = Math.ceil(Math.max(rowsKnown, props.status.processed) / cacheCleanupPageSize)
  const page = Math.floor(current.offset / cacheCleanupPageSize) + 1
  return t('cache.pageNumber', { page, total })
})
</script>

<template>
  <div v-if="status.processed" class="cleanup-details">
    <details @toggle="expanded = ($event.currentTarget as HTMLDetailsElement).open">
      <summary>{{ t('cache.cleanup.details') }}</summary>
      <p v-if="loading && !result" class="muted" role="status">{{ t('cache.loading') }}</p>
      <div v-if="result?.items.length" class="result-scroll" role="region" :aria-label="t('cache.cleanup.details')" tabindex="0">
        <table class="table table-sm" :aria-busy="loading">
          <thead>
            <tr><th scope="col">{{ t('cache.cleanup.entry') }}</th><th scope="col">{{ t('cache.cleanup.source') }}</th>
              <th scope="col">{{ t('cache.cleanup.result') }}</th><th scope="col">{{ t('cache.cleanup.reason') }}</th></tr>
          </thead>
          <tbody>
            <tr v-for="item in result.items" :key="item.id">
              <th scope="row"><bdi>{{ item.id }}</bdi></th>
              <td>{{ t(cacheSources[item.source]) }}
                <small v-if="item.taskId" class="muted task">{{ t('cache.task') }} <bdi>{{ item.taskId }}</bdi></small></td>
              <td><span class="badge badge-sm badge-soft" :class="outcomes[item.outcome].tone">{{ t(outcomes[item.outcome].label) }}</span></td>
              <td><bdi>{{ formatCleanupReason(item, t) }}</bdi><code class="muted task">{{ item.code }}</code></td>
            </tr>
          </tbody>
        </table>
      </div>
      <nav v-if="result && (result.offset > 0 || result.next !== null)" class="pages" :aria-label="t('cache.cleanup.pagination')">
        <span role="status">{{ pageText }}</span>
        <div class="join">
          <button type="button" class="btn btn-sm join-item" :disabled="loading || result.offset === 0"
            @click="change(Math.max(0, result.offset - cacheCleanupPageSize))">{{ t('cache.previousPage') }}</button>
          <button type="button" class="btn btn-sm join-item" :disabled="loading || result.next === null"
            @click="change(result.next)">{{ t('cache.nextPage') }}</button>
        </div>
      </nav>
    </details>
  </div>
</template>

<style scoped>
.cleanup-details { min-inline-size: 0; }
details > :not(summary) { margin-block-start: 0.5rem; }
summary { cursor: pointer; }
.pages { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 0.5rem; }
.result-scroll { overflow: auto; max-block-size: 20rem; }
.table { min-inline-size: 29rem; }
.muted { color: var(--appearance-muted); font-size: 0.8125rem; }
.task { display: block; overflow-wrap: anywhere; }
</style>
