<script setup lang="ts">
import 'daisyui/components/progress.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/steps.css'
import { downloadKindLabel, type DownloadJob } from '@/desktop/bridge'
import InstallerConfirmation from './InstallerConfirmation.vue'
import { downloadPercent, formatDownloadDuration, formatBytes, jobProgress, installSteps, jobPhaseLabels } from '@/features/downloads/jobs'

const props = defineProps<{ job: DownloadJob, pending: boolean, featured?: boolean }>()
const emit = defineEmits<{ control: [op: 'pause' | 'resume' | 'cancel'] }>()
const t = useUiText()
const cancelDialog = useTemplateRef<HTMLDialogElement>('cancelDialog')
const cancelTitle = useId()
const review = ref(false)
const display = computed(() => jobProgress(props.job, t))
const percent = computed(() => downloadPercent(props.job))
const step = computed(() => props.job.kind === 'launcherInstaller' ? -1 : installSteps.findIndex(phase => phase === props.job.phase))
const canPause = computed(() => props.job.kind !== 'remoteMod' && ['downloading', 'queued', 'paused'].includes(props.job.phase))
const canCancelMod = computed(() => props.job.kind === 'remoteMod' && ['queued', 'downloading'].includes(props.job.phase))
const waitingForConsent = computed(() => props.job.kind === 'game' && props.job.phase === 'awaiting_installer')
// 任务阶段发生变化后，等待中的二次确认不再对应原来的操作。
watch(() => props.job.phase, () => { cancelDialog.value?.close(); review.value = false })
function cancel() {
  if (props.pending) return
  cancelDialog.value?.close()
  emit('control', 'cancel')
}
</script>

<template>
  <div :id="`download-${job.jobId}`" tabindex="-1" class="job" :class="{ featured, installing: step >= 0, complete: job.phase === 'complete' }">
    <div class="summary">
      <template v-if="!featured">
        <span class="kind">{{ downloadKindLabel(job.kind, t) }}</span>
        <h3><bdi>{{ job.name }}</bdi></h3>
      </template>
      <span class="phase">{{ job.phase === 'paused' && job.error ? t('download.job.networkPaused') : display.label }}</span>
    </div>
    <div v-if="job.installProgress" class="transfer">
      <div class="figures"><span>{{ display.detail }}</span><span v-if="display.percent !== undefined">{{ display.percent }}%</span></div>
      <progress v-if="display.percent !== undefined" class="progress progress-primary" :aria-label="display.label" :value="display.percent" max="100" />
    </div>
    <div v-else-if="job.phase === 'downloading' || (job.received > 0 && ['paused', 'pausing', 'cancelling'].includes(job.phase))" class="transfer">
      <div class="figures">
        <span>{{ formatBytes(job.received) }}<template v-if="job.total !== null"> / {{ formatBytes(job.total) }}</template></span>
        <span v-if="percent !== undefined">{{ percent }}%</span>
      </div>
      <progress v-if="percent !== undefined" class="progress progress-primary" :aria-label="t('download.job.transferProgress')" :value="percent" max="100" />
      <small v-if="job.phase === 'downloading' && job.total !== null && job.etaSeconds !== null">{{ t('download.job.estimatedTime', { time: formatDownloadDuration(job.etaSeconds) }) }}</small>
    </div>
    <template v-if="step >= 0">
      <ol v-if="job.kind !== 'game' && job.kind !== 'migoto' && job.kind !== 'remoteMod'" class="steps" :aria-label="t('download.job.installProgress')">
        <li v-for="(phase, index) in installSteps" :key="phase" class="step" :class="{ 'step-primary': index <= step }" :aria-current="index === step ? 'step' : undefined">
          {{ t(jobPhaseLabels[phase]) }}
        </li>
      </ol>
      <p class="detail">{{ t(job.kind === 'migoto' ? 'migoto.download.finishing' : 'download.job.cannotCancelInstall') }}<template v-if="!job.installProgress && display.detail"> · {{ display.detail }}</template></p>
    </template>
    <p v-if="job.kind === 'launcherInstaller' && job.phase === 'complete'" class="detail">
      {{ t('download.launcherInstaller.destination') }} <bdi dir="ltr"><code>{{ job.destinationPath }}</code></bdi>
    </p>
    <details v-if="job.error || job.phase === 'failed'" class="detail">
      <summary>{{ t('download.job.details') }}</summary>
      <p>
        {{ job.error ?? '' }}
        <template v-if="job.phase === 'failed'">{{ job.error ? ' · ' : '' }}<bdi>{{ t('download.job.reference', { id: job.jobId }) }}</bdi></template>
      </p>
    </details>
    <template v-if="canPause || canCancelMod || waitingForConsent">
      <div class="actions">
        <button v-if="waitingForConsent" type="button" class="btn btn-sm btn-primary" @click="review = true">{{ t('download.installer.review') }}</button>
        <button v-else-if="canPause" type="button" class="btn btn-sm" :disabled="pending" @click="emit('control', job.phase === 'paused' ? 'resume' : 'pause')">{{ t(job.phase === 'paused' ? 'download.action.resume' : 'download.action.pause') }}</button>
        <button type="button" class="btn btn-sm btn-ghost" aria-haspopup="dialog" :disabled="pending" @click="cancelDialog?.showModal()">{{ t('download.action.cancel') }}</button>
      </div>
      <dialog ref="cancelDialog" class="modal" :aria-labelledby="cancelTitle">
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
.modal-box { background: var(--surface); color: var(--text); }
@media (max-width: 35rem) { .job:not(.featured) { display: flex; flex-direction: column; align-items: stretch; } .actions { justify-content: start; } }
</style>
