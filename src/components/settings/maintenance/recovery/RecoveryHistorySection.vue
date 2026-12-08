<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/table.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataHistoryPage } from '@/desktop/bridge'

defineProps<{
  canOpen: boolean
  open: boolean
  history?: MetadataHistoryPage
  historyIndex: number
  busy: boolean
  occupied: boolean
  label: (group: string, value: string) => string
  formatDate: (time: number | null | undefined) => string
}>()

const emit = defineEmits<{
  toggle: []
  page: [index: number, direction: 'prev' | 'next' | 'retry']
}>()

const t = useUiText()
const historyTones: Record<string, string> = {
  complete: 'badge-success',
  interrupted: 'badge-warning',
  failed: 'badge-error',
  deleted: 'badge-error',
  cancelled: 'badge-ghost',
  visibility: 'badge-info',
}

function historyStatusTone(status: string) {
  return historyTones[status] ?? 'badge-ghost'
}
</script>

<template>
  <section class="history-panel" aria-labelledby="metadata-history-heading">
    <div class="history-body">
      <header class="history-head">
        <div class="history-head__title">
          <h3 id="metadata-history-heading" class="history-title">{{ t('dataRecovery.history.title') }}</h3>
          <span class="badge badge-xs badge-ghost">{{ t('dataRecovery.center.history.badge') }}</span>
          <span v-if="open && history" class="badge badge-xs badge-ghost tabular-nums">{{ history.rows.length }}</span>
        </div>

        <!-- 切换按钮置于 #metadata-history 之外，避免与分页按钮混淆。 -->
        <button v-if="canOpen" type="button" class="btn btn-xs" :class="{ 'btn-active': open }"
          :disabled="occupied" aria-controls="metadata-history" :aria-expanded="open" @click="emit('toggle')">
          <AppIcon name="layers" />
          {{ t(open ? 'dataRecovery.closeHistory' : 'dataRecovery.openHistory') }}
        </button>
      </header>

      <p class="history-note">
        {{ t(open ? 'dataRecovery.history.readOnly' : 'dataRecovery.center.history.collapsedHint') }}
      </p>

      <div v-show="open" id="metadata-history">
        <template v-if="open">
          <template v-if="history">
            <div v-if="!history.rows.length" class="history-empty">
              <p>{{ t('dataRecovery.history.empty') }}</p>
            </div>
            <div v-else class="table-panel">
              <div class="table-scroll">
                <table class="table table-sm recovery-table">
                  <thead>
                    <tr>
                      <th scope="col">{{ t('dataRecovery.item') }}</th>
                      <th scope="col">{{ t('dataRecovery.stateLabel') }}</th>
                      <th scope="col">{{ t('dataRecovery.details') }}</th>
                      <th scope="col">{{ t('dataRecovery.history.updated') }}</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="(row, index) in history.rows" :key="row.cursor ?? index">
                      <th scope="row" class="item-cell">
                        <div class="item-identity">
                          <span class="item-kind">{{ label('kind', row.kind) }}</span>
                          <code class="item-key"><bdi>{{ row.runId ?? row.jobId ?? row.key }}</bdi></code>
                        </div>
                      </th>
                      <td class="state-cell">
                        <div class="history-state">
                          <span class="badge badge-sm badge-soft" :class="historyStatusTone(row.status)">
                            {{ label('historyStatus', row.status) }}
                          </span>
                          <span v-if="row.hidden" class="badge badge-xs badge-ghost">
                            {{ t('dataRecovery.history.hidden') }}
                          </span>
                        </div>
                      </td>
                      <td class="details-cell">
                        <div class="detail-stack">
                          <p v-if="row.subjectKind" class="detail-line">
                            {{ label('historySubject', row.subjectKind) }} <code class="detail-code"><bdi>{{ row.subjectId }}</bdi></code>
                          </p>
                          <p v-if="row.runId && row.jobId" class="detail-line">{{ t('dataRecovery.history.job', { id: row.jobId }) }}</p>
                          <p v-if="row.action" class="detail-line">{{ label('historyAction', row.action) }}</p>
                          <p v-if="row.stageCount != null" class="detail-line detail-line--muted">
                            {{ t('dataRecovery.history.stageCount', { n: row.stageCount }) }}
                          </p>
                          <p v-if="row.retryOf" class="detail-line detail-line--muted">
                            {{ t('dataRecovery.history.retryOf', { id: row.retryOf }) }}
                          </p>
                          <p v-if="row.revision" class="detail-line detail-line--muted">
                            {{ t('dataRecovery.history.revision', { n: row.revision }) }}
                          </p>
                        </div>
                      </td>
                      <td class="date-cell">{{ formatDate(row.updatedMs) }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>

            <nav v-if="historyIndex || history.nextCursor" class="history-pagination" :aria-label="t('dataRecovery.history.pages')">
              <button type="button" class="btn btn-sm" :disabled="occupied || !historyIndex"
                @click="emit('page', historyIndex - 1, 'prev')">
                {{ t('dataRecovery.history.previous') }}
              </button>
              <button type="button" class="btn btn-sm" :disabled="occupied || !history.nextCursor"
                @click="emit('page', historyIndex + 1, 'next')">
                {{ t('dataRecovery.history.next') }}
              </button>
            </nav>
          </template>

          <div v-else-if="busy" class="history-empty" role="status">
            <span class="loading loading-spinner loading-sm" aria-hidden="true" />
            <span>{{ t('dataRecovery.working') }}</span>
          </div>

          <div v-else class="history-retry">
            <button type="button" class="btn btn-sm" @click="emit('page', 0, 'retry')">{{ t('settings.retry') }}</button>
          </div>
        </template>
      </div>
    </div>
  </section>
</template>

<style scoped>
.history-panel {
  min-inline-size: 0;
  background: transparent;
}

.history-body {
  display: grid;
  gap: 0.5rem;
  min-inline-size: 0;
  padding: 0.875rem var(--group-inset);
}

.history-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

.history-head__title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.history-title {
  margin: 0;
  font-size: 0.875rem;
  font-weight: 600;
}

.history-note {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.history-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.5rem;
  padding: 1.25rem 1rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.table-panel {
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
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
  padding: 0.625rem 0.75rem;
  vertical-align: top;
  text-align: start;
}

.recovery-table thead tr {
  background: color-mix(in srgb, var(--color-base-200) 70%, var(--color-base-100));
}

.recovery-table thead th {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
  white-space: nowrap;
}

.recovery-table tbody tr {
  border-block-start: 1px solid var(--appearance-border);
}

.item-cell { min-inline-size: 11rem; }
.item-identity { display: grid; justify-items: start; gap: 0.25rem; }
.item-kind { font-size: 0.8125rem; font-weight: 600; }

.item-key {
  padding: 0.0625rem 0.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.25rem;
  background: var(--color-base-200);
  font: 0.75rem/1.35 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.state-cell { white-space: nowrap; }
.history-state { display: grid; justify-items: start; gap: 0.25rem; }
.details-cell { min-inline-size: 12rem; max-inline-size: 28rem; overflow-wrap: anywhere; }
.detail-stack { display: grid; gap: 0.25rem; font-size: 0.8125rem; line-height: 1.4; }
.detail-line { color: var(--text); }
.detail-line--muted { color: var(--appearance-muted); font-size: 0.75rem; }
.detail-code { font: 0.75rem/1.4 ui-monospace, monospace; }

.date-cell {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.history-pagination {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 0.5rem;
  margin-block-start: 0.625rem;
}

.history-retry {
  display: flex;
  justify-content: flex-start;
}

.tabular-nums { font-variant-numeric: tabular-nums; }
.badge { white-space: nowrap; }
</style>
