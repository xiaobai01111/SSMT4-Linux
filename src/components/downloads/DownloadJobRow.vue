<script setup lang="ts">
import 'daisyui/components/progress.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/steps.css'
import { downloadKindLabel, type DownloadJob } from '@/desktop/bridge'
import InstallerConfirmation from './InstallerConfirmation.vue'
import { downloadPercent, formatDownloadDuration, formatBytes, jobProgress, installSteps, jobPhaseLabels } from '@/features/downloads/jobs'
import { downloadJobReason } from '@/features/downloads/notices'

// history 呈现已结束的任务：没有进度与操作，改为紧凑单行并突出最终状态。
const props = defineProps<{ job: DownloadJob, pending: boolean, featured?: boolean, history?: boolean }>()
const emit = defineEmits<{ control: [op: 'pause' | 'resume' | 'cancel'] }>()
const t = useUiText()
const cancelDialog = useTemplateRef<HTMLDialogElement>('cancelDialog')
const cancelTitle = useId()
const review = ref(false)
const display = computed(() => jobProgress(props.job, t))
// 结束状态只分三类：成功、失败、已取消；其余阶段在历史中不会出现。
const outcome = computed(() => props.job.phase === 'complete' ? 'success'
  : props.job.phase === 'failed' ? 'error'
    : props.job.phase === 'cancelled' ? 'muted' : '')
const percent = computed(() => downloadPercent(props.job))
const step = computed(() => props.job.kind === 'launcherInstaller' ? -1 : installSteps.findIndex(phase => phase === props.job.phase))
// 历史行只展示结果。旧快照没有公开操作时也不能据阶段推测权限。
const actions = computed(() => props.history ? [] : props.job.actions ?? [])
const canCancel = computed(() => actions.value.includes('cancel'))
const waitingForConsent = computed(() => actions.value.includes('reviewInstaller'))
// 相同阶段也可能换了任务或收回操作，等待中的二次确认随之失效。
watch([() => props.job.jobId, () => props.job.phase, canCancel, waitingForConsent], () => {
  cancelDialog.value?.close()
  review.value = false
})
function cancel() {
  if (props.pending || !canCancel.value) return
  cancelDialog.value?.close()
  emit('control', 'cancel')
}
</script>

<template>
  <div :id="`download-${job.jobId}`" tabindex="-1" class="job" :class="{ featured, history, installing: step >= 0, complete: job.phase === 'complete' }" :data-outcome="history ? outcome : undefined">
    <div class="summary">
      <template v-if="!featured">
        <span class="kind">{{ downloadKindLabel(job.kind, t) }}</span>
        <h3><bdi>{{ job.name }}</bdi></h3>
      </template>
      <span v-if="!history" class="phase">{{ job.phase === 'paused' && job.error ? t('download.job.networkPaused') : display.label }}</span>
      <span v-else class="phase outcome">{{ display.label }}</span>
    </div>
    <div v-if="job.installProgress && !history" class="transfer">
      <div class="figures"><span>{{ display.detail }}</span><span v-if="display.percent !== undefined">{{ display.percent }}%</span></div>
      <progress v-if="display.percent !== undefined" class="progress progress-primary" :aria-label="display.label" :value="display.percent" max="100" />
    </div>
    <div v-else-if="!history && (job.phase === 'downloading' || (job.received > 0 && ['paused', 'pausing', 'cancelling'].includes(job.phase)))" class="transfer">
      <div class="figures">
        <span>{{ formatBytes(job.received) }}<template v-if="job.total !== null"> / {{ formatBytes(job.total) }}</template></span>
        <span v-if="percent !== undefined">{{ percent }}%</span>
      </div>
      <progress v-if="percent !== undefined" class="progress progress-primary" :aria-label="t('download.job.transferProgress')" :value="percent" max="100" />
      <small v-if="job.phase === 'downloading' && job.total !== null && job.etaSeconds !== null">{{ t('download.job.estimatedTime', { time: formatDownloadDuration(job.etaSeconds) }) }}</small>
    </div>
    <template v-if="step >= 0 && !history">
      <ol v-if="job.kind !== 'game' && job.kind !== 'migoto' && job.kind !== 'remoteMod'" class="steps" :aria-label="t('download.job.installProgress')">
        <li v-for="(phase, index) in installSteps" :key="phase" class="step" :class="{ 'step-primary': index <= step }" :aria-current="index === step ? 'step' : undefined">
          {{ t(jobPhaseLabels[phase]) }}
        </li>
      </ol>
      <p class="detail">{{ t(job.kind === 'migoto' ? 'migoto.download.finishing' : 'download.job.cannotCancelInstall') }}<template v-if="!job.installProgress && display.detail"> · {{ display.detail }}</template></p>
    </template>
    <p v-if="job.kind === 'launcherInstaller' && job.phase === 'complete' && 'destinationPath' in job" class="detail">
      {{ t('download.launcherInstaller.destination') }} <bdi dir="ltr"><code>{{ job.destinationPath }}</code></bdi>
    </p>
    <details v-if="job.error || job.phase === 'failed'" class="detail">
      <summary>{{ t('download.job.details') }}</summary>
      <p>
        {{ downloadJobReason(job, t) ?? '' }}
        <template v-if="job.phase === 'failed'">{{ job.error ? ' · ' : '' }}<bdi>{{ t('download.job.reference', { id: job.jobId }) }}</bdi></template>
      </p>
    </details>
    <template v-if="actions.length">
      <div class="actions">
        <button v-if="waitingForConsent" type="button" class="btn btn-sm btn-primary" @click="review = true">{{ t('download.installer.review') }}</button>
        <button v-if="actions.includes('pause')" type="button" class="btn btn-sm" :disabled="pending" @click="emit('control', 'pause')">{{ t('download.action.pause') }}</button>
        <button v-if="actions.includes('resume')" type="button" class="btn btn-sm" :disabled="pending" @click="emit('control', 'resume')">{{ t('download.action.resume') }}</button>
        <button v-if="canCancel" type="button" class="btn btn-sm btn-ghost" aria-haspopup="dialog" :disabled="pending" @click="cancelDialog?.showModal()">{{ t('download.action.cancel') }}</button>
      </div>
      <dialog v-if="canCancel" ref="cancelDialog" class="modal" :aria-labelledby="cancelTitle">
        <div class="modal-box">
          <h3 :id="cancelTitle">{{ t('download.job.cancelTitle') }}</h3>
          <form method="dialog" class="modal-action">
            <button class="btn btn-sm btn-ghost" autofocus>{{ t('download.job.keep') }}</button>
            <button type="button" class="btn btn-sm" :disabled="pending" @click="cancel">{{ t('download.job.confirmCancel') }}</button>
          </form>
        </div>
      </dialog>
    </template>
    <InstallerConfirmation v-if="review && waitingForConsent" :job-id="job.jobId" @closed="review = false" />
  </div>
</template>

<style scoped>
.job { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 0.35rem 1rem; padding: 0.8rem var(--gutter); overflow-wrap: anywhere; }
.featured { display: block; padding: 0; }
.installing { --color-primary: var(--installed); }
.summary, .figures, .actions { display: flex; align-items: center; flex-wrap: wrap; gap: 0.4rem 0.875rem; }
h3 { font-size: 0.98rem; margin: 0; }
.kind { color: var(--network); font-size: 0.75rem; font-weight: 650; }
.phase, .detail, small { color: var(--muted); font-size: 0.8125rem; }
.phase::before { display: inline-block; content: ''; width: 0.4rem; height: 0.4rem; margin-inline-end: 0.4rem; border-radius: 50%; background: currentColor; }
.featured .phase { color: var(--network); font-weight: 650; }
.installing .phase, .complete .phase { color: var(--installed); }
.transfer, .detail { grid-column: 1 / -1; }
.figures { justify-content: space-between; margin-block-start: 0.35rem; font-size: 0.8125rem; font-variant-numeric: tabular-nums; }
.progress { display: block; width: 100%; height: 0.375rem; margin: 0.4rem 0; }
.actions { grid-column: 2; grid-row: 1; justify-content: end; }
.featured .actions, .steps, .detail { margin: 0.7rem 0 0; }
.featured .actions { justify-content: start; }
.steps { max-width: 100%; padding: 0; font-size: 0.8125rem; }
.step { min-inline-size: 0; padding-inline: 0.5rem; }
.step[aria-current='step'] { font-weight: 650; color: var(--installed); }
.detail summary { cursor: pointer; }

/* 历史行：已结束任务没有进度与操作，收成紧凑单行。
   名称占满剩余宽度，最终状态用语义色徽标靠右，一眼可分辨成功与失败。 */
.history {
  grid-template-columns: minmax(0, 1fr);
  gap: 0.25rem;
  padding-block: 0.625rem;
}
.history .summary { flex-wrap: nowrap; gap: 0.5rem 0.625rem; }
.history .kind { flex: none; }
.history h3 { min-inline-size: 0; flex: 1; font-size: 0.9375rem; font-weight: 550; }
.history .phase { flex: none; }
.history .outcome {
  padding: 0.125rem 0.5rem;
  border: 1px solid color-mix(in srgb, var(--outcome, var(--muted)) 30%, transparent);
  border-radius: 1rem;
  background: color-mix(in srgb, var(--outcome, var(--muted)) 10%, transparent);
  color: var(--outcome, var(--muted));
  font-weight: 600;
}
.history .outcome::before { display: none; }
.history[data-outcome="success"] { --outcome: var(--installed); }
.history[data-outcome="error"] { --outcome: var(--danger, light-dark(#942e23, #ffb1a7)); }
.history[data-outcome="muted"] { --outcome: var(--muted); }
/* 历史行的错误详情整行展开，不再挤在右侧空列。 */
.history .detail { margin-block-start: 0.125rem; }
.modal-box { background: var(--surface); color: var(--text); }
@media (max-width: 35rem) { .job:not(.featured) { display: flex; flex-direction: column; align-items: stretch; } .actions { justify-content: start; } }
</style>
