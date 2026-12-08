<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import 'daisyui/components/modal.css'
import 'daisyui/components/select.css'
import { replyValue, type InstallerDetails } from '@/desktop/bridge'
import { downloadErrorKey, downloadFailureText } from '@/features/downloads/notices'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{ jobId: string }>()
const emit = defineEmits<{ closed: [] }>()
const t = useUiText(), store = useVersionJobsStore()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const details = shallowRef<InstallerDetails>()
const runtime = ref(''), reading = ref(false), retryReview = ref(false)
const failure = shallowRef<{ type: 'error' | 'warning', text: string, key?: string }>()
const fallback = 'download.installer.readFailed'

useFeedbackNotice(() => failure.value ? {
  type: failure.value.type, title: t('download.installer.title'), text: failure.value.key ? t(failure.value.key) : failure.value.text,
  action: { label: t('download.action.retry'), run: load, disabled: () => reading.value || store.pending.has(props.jobId) },
} : undefined)

async function load() {
  if (reading.value) return
  // 点击重查时撤销上次选择；同名运行时可能已经移除或换了路径。
  runtime.value = ''; details.value = undefined; retryReview.value = false
  const bridge = window.ssmt4Desktop?.downloads
  if (!bridge) { failure.value = { type: 'error', text: t(fallback), key: fallback }; return }
  reading.value = true
  try {
    details.value = await replyValue(bridge.installerDetails(props.jobId), t(fallback))
    failure.value = details.value.unavailable
      ? { type: 'warning', text: details.value.unavailable, key: downloadErrorKey(details.value.unavailableCode) }
      : undefined
  } catch (cause) {
    failure.value = { type: 'error', text: handledFailure('downloads_installer', cause, {
      notice: downloadFailureText(cause, t(fallback), t), taskId: props.jobId,
    }) }
  } finally { reading.value = false }
}

async function run() {
  // 只回传当前列表里的不透明键；目标盘、安装介质和命令行在宿主冻结。
  if (!details.value?.runtimes.some(r => r.key === runtime.value)) return
  const job = await store.confirmInstaller(props.jobId, runtime.value)
  if (job) dialog.value?.close()
  // 提交失败由下载队列通知；保留当前选择，也允许重查可能已更新的运行时列表。
  else retryReview.value = true
}
onMounted(() => { dialog.value?.showModal(); void load() })
</script>

<template>
  <dialog ref="dialog" class="modal" aria-labelledby="installer-title" aria-describedby="installer-risk" @close="emit('closed')">
    <div class="modal-box consent">
      <header>
        <div class="heading"><h2 id="installer-title">{{ t('download.installer.title') }}</h2><small>{{ t('download.installer.task', { id: jobId }) }}</small></div>
        <p id="installer-risk">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true">
            <path d="M12 3 22 21H2ZM12 9v5m0 3v.1" />
          </svg>
          {{ t('download.installer.risk') }}
        </p>
      </header>
      <div class="review-body">
        <template v-if="details">
          <section :aria-label="t('download.installer.file')">
            <h3 class="filename"><bdi>{{ details.setup }}</bdi></h3>
            <dl class="metadata">
              <dt>{{ t('download.installer.source') }}</dt><dd><bdi>{{ details.source }}</bdi></dd>
              <dt>{{ t('download.installer.sha256') }}</dt><dd><code dir="ltr">{{ details.sha256 }}</code></dd>
            </dl>
          </section>
          <dl class="paths">
            <dt>{{ t('download.installer.gameDir') }}</dt><dd><code dir="ltr">{{ details.gameDir }}</code></dd>
            <dt>{{ t('download.installer.prefix') }}</dt><dd><code dir="ltr">{{ details.prefix }}</code></dd>
          </dl>
          <section class="destination">
            <h3>{{ t('download.installer.wizard') }}</h3>
            <template v-if="details.windowsPrefixEntry">
              <strong>{{ t('download.installer.destinationPrefix') }}</strong>
              <code dir="ltr">{{ details.windowsPrefixEntry }}</code>
            </template>
            <strong>{{ t(details.windowsPrefixEntry ? 'download.installer.destinationAlternative' : 'download.installer.destination') }}</strong>
            <code dir="ltr">{{ details.windowsDir }}</code>
          </section>
        </template>
        <p v-if="reading" role="status">{{ t('download.installer.loading') }}</p>
      </div>
      <footer>
        <label v-if="details">{{ t('download.installer.localProton') }}
          <select v-model="runtime" class="select select-sm" required :disabled="!!details.unavailable || !details.runtimes.length">
            <option value="" disabled>{{ t('download.installer.selectRuntime') }}</option>
            <option v-for="item in details.runtimes" :key="item.key" :value="item.key">{{ item.name }} · {{ item.path }}</option>
          </select>
        </label>
        <div class="modal-action">
          <button v-if="retryReview" type="button" class="btn btn-sm" :disabled="reading || store.pending.has(jobId)" @click="load">{{ t('download.action.retry') }}</button>
          <form method="dialog"><button class="btn btn-sm" autofocus>{{ t('download.installer.defer') }}</button></form>
          <button type="button" class="btn btn-sm btn-primary" :disabled="!runtime || !!details?.unavailable || store.pending.has(jobId)" @click="run">{{ t('download.installer.run') }}</button>
        </div>
      </footer>
    </div>
  </dialog>
</template>

<style scoped>
/* 覆盖 modal-box 的 32rem 上限；正文单独滚动，确认操作不会被长路径推离视口。 */
.consent {
  --inset: clamp(.875rem, 3vw, 1.625rem);
  width: min(48rem, calc(100% - 1.5rem)); max-width: none; max-height: calc(100dvh - 1.5rem);
  display: grid; grid-template: auto minmax(0, 1fr) auto / minmax(0, 1fr); padding: 0; overflow: hidden;
  border: 1px solid var(--surface-border); border-radius: .75rem; background: var(--surface); color: var(--text); overflow-wrap: anywhere;
}
header, .review-body, footer { padding-inline: var(--inset); }
header { padding-block: 1rem .875rem; border-block-end: 1px solid var(--surface-border); }
.heading { display: flex; align-items: baseline; flex-wrap: wrap; justify-content: space-between; gap: .25rem .75rem; }
h2, h3, p, dl, dd { margin: 0; }
h2 { font-size: 1.4rem; line-height: 1.25; }
h3 { font-size: 1rem; }
small, dt { color: var(--muted); font-size: .8125rem; }
#installer-risk { display: flex; align-items: start; gap: .5rem; margin-block-start: .65rem; font-size: .9rem; }
#installer-risk svg { width: 1.15rem; flex: none; margin-block-start: .1rem; color: var(--color-warning, light-dark(#8a4a06, #ffb766)); }
.review-body { overflow: auto; overscroll-behavior: contain; scrollbar-width: thin; }
.review-body > * { padding-block: .875rem; }
.review-body > * + * { border-block-start: 1px solid var(--surface-border); }
.filename, dd { user-select: text; }
.metadata, .destination { display: grid; align-items: baseline; grid-template-columns: auto minmax(0, 1fr); gap: .3rem 1rem; font-size: .875rem; }
.metadata { margin-block-start: .45rem; }
code { font: .8125rem/1.5 ui-monospace, monospace; user-select: all; }
.paths dd + dt { margin-block-start: .6rem; }
.destination { grid-template-columns: minmax(0, 37%) minmax(0, 1fr); }
.destination h3 { grid-column: 1 / -1; }
.destination strong { font-weight: 500; }
footer { display: flex; flex-wrap: wrap; align-items: end; gap: .65rem 1rem; padding-block: .8rem; border-block-start: 1px solid var(--surface-border); }
label { display: grid; flex: 1 1 16rem; min-width: 0; max-width: 21rem; gap: .25rem; font-size: .8125rem; font-weight: 600; }
.select { width: 100%; min-width: 0; max-width: none; font-weight: 400; }
.modal-action { margin: 0 0 0 auto; flex-wrap: wrap; }
@media (max-width: 40rem) {
  .metadata, .destination { grid-template-columns: minmax(0, 1fr); gap: .15rem; }
  .metadata dd + dt, .destination code + strong { margin-block-start: .45rem; }
  label { flex-basis: 100%; max-width: none; }
}
</style>
