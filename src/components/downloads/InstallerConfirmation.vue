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
const locations = [['source', 'download.installer.source'], ['setup', 'download.installer.file'], ['sha256', 'download.installer.sha256'],
  ['gameDir', 'download.installer.gameDir'], ['prefix', 'download.installer.prefix']] as const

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
      <header><small>{{ t('download.installer.task', { id: jobId }) }}</small><h2 id="installer-title">{{ t('download.installer.title') }}</h2></header>
      <p id="installer-risk">{{ t('download.installer.risk') }}</p>
      <template v-if="details">
        <dl><template v-for="[field, label] in locations" :key="field"><dt>{{ t(label) }}</dt><dd><bdi>{{ details[field] }}</bdi></dd></template></dl>
        <section class="destination">
          <template v-if="details.windowsPrefixEntry">
            <strong>{{ t('download.installer.destinationPrefix') }}</strong>
            <code dir="ltr">{{ details.windowsPrefixEntry }}</code>
          </template>
          <strong>{{ t(details.windowsPrefixEntry ? 'download.installer.destinationAlternative' : 'download.installer.destination') }}</strong>
          <code dir="ltr">{{ details.windowsDir }}</code>
        </section>
        <label>{{ t('download.installer.localProton') }}
          <select v-model="runtime" class="select" :disabled="!!details.unavailable || !details.runtimes.length">
            <option value="" disabled>{{ t('download.installer.selectRuntime') }}</option>
            <option v-for="item in details.runtimes" :key="item.key" :value="item.key">{{ item.name }} · {{ item.path }}</option>
          </select>
        </label>
      </template>
      <p v-if="reading" role="status">{{ t('download.installer.loading') }}</p>
      <footer>
        <button v-if="retryReview" type="button" class="btn btn-sm" :disabled="reading || store.pending.has(jobId)" @click="load">{{ t('download.action.retry') }}</button>
        <form method="dialog"><button class="btn btn-sm">{{ t('download.installer.defer') }}</button></form>
        <button type="button" class="btn btn-sm btn-primary" :disabled="!runtime || !!details?.unavailable || store.pending.has(jobId)" @click="run">{{ t('download.installer.run') }}</button>
      </footer>
    </div>
  </dialog>
</template>

<style scoped>
.consent { width: min(37rem, 94vw); max-height: 90dvh; display: grid; gap: 1rem; padding: clamp(1rem, 3vw, 1.75rem); background: var(--surface); color: var(--text); }
h2, p, dl, dd { margin: 0; }
small, dt { color: var(--muted); font-size: .82rem; }
dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: .5rem 1rem; font-size: .88rem; }
dd { overflow-wrap: anywhere; user-select: text; }
.destination { display: grid; gap: .25rem; padding: .7rem; background: var(--sidebar); border-radius: .4rem; }
code { user-select: all; overflow-wrap: anywhere; }
label { display: grid; gap: .3rem; } .select { width: 100%; max-width: 100%; }
footer { display: flex; gap: .5rem; justify-content: end; }
</style>
