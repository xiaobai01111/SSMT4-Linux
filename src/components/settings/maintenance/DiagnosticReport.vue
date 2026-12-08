<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/modal.css'
import type { DiagnosticReportPreview, MetadataBridge } from '@/desktop/metadata'

const props = defineProps<{ bridge: Pick<MetadataBridge, 'previewDiagnosticReport' | 'saveDiagnosticReport'> }>()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('reportDialog')
const previewButton = useTemplateRef<HTMLButtonElement>('previewButton')
const saveButton = useTemplateRef<HTMLButtonElement>('saveButton')
const report = shallowRef<DiagnosticReportPreview>()
const busy = ref<'prepare' | 'save'>()
const feedback = shallowRef<{
  kind: 'prepareFailed' | 'saveFailed' | 'expired' | 'saved' | 'publishedUnsynced'
  filename?: string
}>()

useFeedbackNotice(() => {
  if (!feedback.value) return
  const { kind, filename } = feedback.value
  return {
    type: kind === 'saved' ? 'success' : kind === 'publishedUnsynced' ? 'warning' : 'error',
    title: t('dataRecovery.diagnosticReport.title'),
    text: t(`dataRecovery.diagnosticReport.${kind}`, filename ? { filename } : undefined),
    persistent: kind !== 'saved',
    logKey: false,
  }
})

async function prepare() {
  if (busy.value || dialog.value?.open) return
  busy.value = 'prepare'
  feedback.value = undefined
  try {
    const reply = await props.bridge.previewDiagnosticReport()
    if (reply && 'value' in reply) {
      report.value = reply.value
      await nextTick()
      dialog.value?.showModal()
      return
    }
  } catch {
    // 预览请求失败时只使用固定文案，不把宿主的正文或路径带进通知。
  } finally {
    busy.value = undefined
  }
  feedback.value = { kind: 'prepareFailed' }
  void nextTick(() => previewButton.value?.focus())
}

function closePreview() {
  dialog.value?.close()
  report.value = undefined
  void nextTick(() => previewButton.value?.focus())
}

function cancelPreview() {
  if (busy.value === 'save') return
  feedback.value = undefined
  closePreview()
}

function expirePreview() {
  // 已尝试发布但无可靠回执时不能把同一份预览当作可重试。
  closePreview()
  feedback.value = { kind: 'expired' }
}

async function save() {
  if (busy.value || !report.value || !dialog.value?.open) return
  busy.value = 'save'
  feedback.value = undefined
  try {
    const reply = await props.bridge.saveDiagnosticReport(report.value.id)
    if (!reply || !('value' in reply)) {
      if (reply?.errorCode === 'METADATA_DIAGNOSTIC_REPORT_EXPIRED') expirePreview()
      else feedback.value = { kind: 'saveFailed' }
      return
    }
    const { status, filename } = reply.value
    if (status === 'cancelled') return
    if (!filename) {
      expirePreview()
      return
    }
    closePreview()
    feedback.value = { kind: status, filename }
  } catch {
    expirePreview()
  } finally {
    busy.value = undefined
    await nextTick()
    if (dialog.value?.open) saveButton.value?.focus()
  }
}
</script>

<template>
  <section class="diagnostic-report" aria-labelledby="diagnostic-report-heading">
    <div class="diagnostic-row">
      <div class="diagnostic-text">
        <h4 id="diagnostic-report-heading" class="diagnostic-title">{{ t('dataRecovery.diagnosticReport.title') }}</h4>
        <p id="diagnostic-report-scope" class="diagnostic-scope">{{ t('dataRecovery.diagnosticReport.scope') }}</p>
      </div>
      <div class="diagnostic-actions">
        <button id="diagnostic-report-preview" ref="previewButton" type="button" class="btn btn-xs"
          aria-haspopup="dialog" aria-controls="diagnostic-report-dialog" aria-describedby="diagnostic-report-scope"
          :disabled="!!busy" :aria-busy="busy === 'prepare'" @click="prepare">
          <span v-if="busy === 'prepare'" class="loading loading-spinner loading-xs" aria-hidden="true" />
          {{ t(busy === 'prepare' ? 'dataRecovery.diagnosticReport.preparing' : 'dataRecovery.diagnosticReport.prepare') }}
        </button>
      </div>
    </div>

    <dialog id="diagnostic-report-dialog" ref="reportDialog" class="modal"
      aria-labelledby="diagnostic-report-title" aria-describedby="diagnostic-report-help" @cancel.prevent="cancelPreview">
      <div v-if="report" class="modal-box diagnostic-modal">
        <h3 id="diagnostic-report-title" class="diagnostic-modal__title">{{ t('dataRecovery.diagnosticReport.previewTitle') }}</h3>
        <p id="diagnostic-report-receipt" class="diagnostic-receipt">{{ t(`dataRecovery.diagnosticReport.receipt.${report.receipt}`) }}</p>
        <p id="diagnostic-report-help" class="diagnostic-scope">{{ t('dataRecovery.diagnosticReport.previewHelp') }}</p>
        <pre id="diagnostic-report-text" tabindex="0" v-text="report.text" />
        <form method="dialog" class="modal-action diagnostic-modal__actions" @submit.prevent="save">
          <button id="diagnostic-report-cancel" type="button" class="btn btn-sm" autofocus
            :disabled="busy === 'save'" @click="cancelPreview">
            {{ t('dataRecovery.diagnosticReport.cancel') }}
          </button>
          <button id="diagnostic-report-save" ref="saveButton" type="submit" class="btn btn-sm btn-primary"
            :disabled="!!busy" :aria-busy="busy === 'save'">
            <span v-if="busy === 'save'" class="loading loading-spinner loading-xs" aria-hidden="true" />
            {{ t('dataRecovery.diagnosticReport.save') }}
          </button>
        </form>
        <p v-if="busy === 'save'" class="diagnostic-scope" role="status">{{ t('dataRecovery.diagnosticReport.saving') }}</p>
      </div>
    </dialog>
  </section>
</template>

<style scoped>
.diagnostic-report {
  padding: 0.875rem var(--group-inset);
}

.diagnostic-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 1rem;
}

.diagnostic-text {
  display: grid;
  gap: 0.1875rem;
  flex: 1 1 20rem;
  max-inline-size: 56rem;
  min-inline-size: 0;
}

.diagnostic-title {
  margin: 0;
  font-size: 0.875rem;
  font-weight: 600;
}

.diagnostic-scope {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.diagnostic-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.diagnostic-modal {
  display: grid;
  gap: 0.75rem;
  max-inline-size: min(48rem, calc(100vw - 2rem));
  padding: 1.25rem 1.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--text);
}

.diagnostic-modal__title {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}

.diagnostic-receipt {
  padding: 0.5rem 0.75rem;
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font-size: 0.8125rem;
  line-height: 1.45;
}

pre {
  max-block-size: 55vh;
  overflow: auto;
  margin: 0;
  padding: 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font: 0.75rem/1.45 ui-monospace, monospace;
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}

pre:focus-visible {
  outline: 2px solid var(--focus);
}

.diagnostic-modal__actions {
  flex-wrap: wrap;
  margin: 0;
}

.diagnostic-modal__actions .btn:not(.btn-primary):enabled {
  background: var(--color-base-200);
  color: var(--text);
}
</style>
