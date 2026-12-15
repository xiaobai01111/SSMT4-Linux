<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/list.css'
import 'daisyui/components/loading.css'
import type { MigotoCheckResult } from '@/features/mods/migoto'
import FilePathText from '@/components/common/FilePathText.vue'
import GameEntryConflict from './GameEntryConflict.vue'

defineProps<{ available: boolean, pending: boolean, failure: string, result?: MigotoCheckResult }>()
const t = useUiText()
const statusBadge = {
  verified: 'badge-success',
  present: 'badge-info',
  missing: 'badge-warning',
  unknown: 'badge-ghost',
} satisfies Record<MigotoCheckResult['checks'][number]['status'], string>
</script>

<template>
  <div class="migoto-check" aria-live="polite">
    <p v-if="!available" class="check-summary">{{ t('migoto.check.desktopOnly') }}</p>
    <p v-else-if="pending" class="check-summary">
      <span class="loading loading-spinner loading-xs" aria-hidden="true" />
      {{ t('migoto.check.pending') }}
    </p>
    <p v-else-if="failure" class="check-summary" data-tone="error" role="alert">{{ t(failure) }}</p>
    <template v-else-if="result">
      <p class="check-summary" :data-tone="result.ready ? 'success' : 'warning'">
        {{ t(result.ready ? 'migoto.check.ready' : 'migoto.check.notReady') }}
      </p>
      <ul v-if="result.checks.length" class="list check-list" role="list">
        <li v-for="item in result.checks" :key="item.id" class="list-row check-item" :data-status="item.status">
          <span class="check-label">{{ t(`migoto.check.item.${item.id}`) }}</span>
          <span class="badge badge-sm badge-soft check-status" :class="statusBadge[item.status]">
            {{ t(`migoto.check.status.${item.status}`) }}
          </span>
          <GameEntryConflict v-if="item.entryConflict" class="list-col-wrap check-detail" :conflict="item.entryConflict" report />
          <FilePathText v-else-if="item.detail?.startsWith('/')" class="list-col-wrap check-detail check-path" :path="item.detail" />
          <bdi v-else-if="item.detail" class="list-col-wrap check-detail" dir="ltr">{{ item.detail }}</bdi>
        </li>
      </ul>
      <p class="check-footnote">{{ t('migoto.check.rendererNotTested') }}</p>
    </template>
  </div>
</template>

<style scoped>
.migoto-check {
  --check-muted: var(--appearance-muted, var(--book-muted, var(--muted)));
  --check-success: var(--color-success, light-dark(#1d6b3a, #7fd69c));
  font-size: 0.875rem;
  overflow-wrap: anywhere;
}

.check-summary {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin: 0;
  padding: 0.5rem 0.6875rem;
  border-inline-start: 2px solid var(--check-tone, var(--color-base-300));
  border-radius: var(--radius-field);
  background: color-mix(in srgb, var(--check-tone, var(--color-base-content)) 9%, var(--color-base-100));
  color: var(--check-tone, var(--check-muted));
  font-weight: 600;
}

.check-summary[data-tone="success"] { --check-tone: var(--check-success); }
.check-summary[data-tone="warning"] { --check-tone: var(--color-warning); }
.check-summary[data-tone="error"] { --check-tone: var(--color-error); }

.check-list {
  display: grid;
  gap: 0.3125rem;
  margin: 0.625rem 0 0;
  padding: 0;
  list-style: none;
}

.check-item {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: baseline;
  gap: 0.1875rem 0.625rem;
  min-inline-size: 0;
  padding: 0.4375rem 0.625rem;
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.check-item::after { display: none; }
.check-item[data-status="missing"] { background: color-mix(in srgb, var(--color-warning) 11%, var(--color-base-100)); }
.check-label { flex: 1 1 10rem; font-weight: 550; }
.check-item[data-status="verified"] .check-status { --badge-color: var(--check-success); }

.check-status {
  max-inline-size: 100%;
  block-size: auto;
  min-block-size: 1.25rem;
  border-radius: 1rem;
  font-weight: 550;
}

.check-detail {
  flex-basis: 100%;
  min-inline-size: 0;
  color: var(--check-muted);
  font-size: 0.8125rem;
}

.check-path { font-size: 0.75rem; line-height: 1.45; }
.check-footnote { margin: 0.625rem 0 0; color: var(--check-muted); font-size: 0.8125rem; }
</style>
