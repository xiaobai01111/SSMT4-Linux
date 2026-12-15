<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import ContentBackdrop from '@/components/layout/ContentBackdrop.vue'
import DownloadActivity from '@/components/downloads/DownloadActivity.vue'
import DownloadJobRow from '@/components/downloads/DownloadJobRow.vue'
import type { DownloadJob } from '@/desktop/bridge'
import { versionLibraries } from '@/features/runtime/versionLibraries'
import { showMessage } from '@/features/feedback/notifications'
import { formatBytes } from '@/features/downloads/jobs'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const t = useUiText()
const store = useVersionJobsStore()
const router = useRouter()
const route = useRoute()
const clearDialog = useTemplateRef<HTMLDialogElement>('clearDialog')
const available = import.meta.client && Boolean(window.ssmt4Desktop?.downloads)
useFeedbackNotice(() => !available ? {
  type: 'info', title: t('download.title'), text: t('download.desktopOnly'),
} : undefined)
const groups = computed(() => {
  const running: DownloadJob[] = [], waiting: DownloadJob[] = []
  let disk: number | null = null
  let rate = 0, queued = 0, paused = 0
  for (const job of store.active) {
    (job.phase === 'queued' || job.phase === 'paused' ? waiting : running).push(job)
    if (job.phase === 'downloading') rate += job.bytesPerSecond
    if (job.diskWriteBytesPerSecond != null) disk = (disk ?? 0) + job.diskWriteBytesPerSecond
    if (job.phase === 'queued') queued++
    if (job.phase === 'paused') paused++
  }
  return { running, waiting, rate, disk, queued, paused }
})

function goBack() {
  if (router.options.history.state.back) router.back()
  else void router.push({ name: 'home' })
}

// 只有宿主确认成功才关闭弹窗；失败时保留，让用户看到通知后仍能重试。
async function clearHistory() {
  if (await store.clearHistory()) {
    clearDialog.value?.close()
    showMessage('success', t('download.history.cleared'))
  }
}
// 从游戏主页来到任务中心时定位同一父号；用户关掉确认页后轮询不会重新打开它。
const requested = computed(() => {
  const id = route.query.job
  return typeof id === 'string' && (store.active.some(job => job.jobId === id) || store.history.some(job => job.jobId === id)) ? id : null
})
watch(requested, async id => {
  if (!id || !import.meta.client) return
  await nextTick()
  const row = document.getElementById(`download-${id}`)
  const history = row?.closest('details')
  if (history) history.open = true
  row?.focus()
}, { immediate: true, flush: 'post' })
// 页面只声明观察期；离开时不停止宿主工作或清空窗口通知。
onMounted(() => store.setVisible(true))
onBeforeUnmount(() => store.setVisible(false))
useHead(() => ({ title: t('download.title') }))
</script>

<template>
  <section class="downloads" aria-labelledby="download-title">
    <ContentBackdrop class="art" />
    <div class="viewport">
      <header class="downloads-header">
        <button type="button" class="btn btn-sm btn-square back" :aria-label="t('download.action.back')" :title="t('download.action.back')" @click="goBack"><AppIcon name="chevron" /></button>
        <span class="download-icon"><AppIcon name="download" /></span>
        <div>
          <h1 id="download-title">{{ t('download.title') }}</h1>
          <p v-if="available" class="overview">
            <span>{{ t('download.overview.networkRate', { speed: `${formatBytes(groups.rate)}/s` }) }}</span> ·
            <span>{{ t('download.overview.diskRate', { speed: groups.disk === null ? '—' : `${formatBytes(groups.disk)}/s` }) }}</span> ·
            <span>{{ t('download.overview.queued', { count: groups.queued }) }}</span>
            <span v-if="groups.paused"> · {{ t('download.overview.paused', { count: groups.paused }) }}</span>
          </p>
        </div>
        <nav class="sources" :aria-label="t('download.sources')">
          <NuxtLink v-for="library in versionLibraries" :key="library.id" class="btn btn-sm" :to="{ name: 'settings', query: { component: library.id } }">
            {{ library.label }}
          </NuxtLink>
          <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'mod-management' } }">
            {{ t('settings.navigation.modManagement') }}
          </NuxtLink>
          <NuxtLink class="btn btn-sm" :to="{ name: 'mods', query: { tab: 'remote' } }">
            {{ t('download.kind.remoteMod') }}
          </NuxtLink>
        </nav>
      </header>
      <template v-if="available">
        <section :aria-label="t('download.activity.inProgress')">
          <DownloadActivity v-for="job in groups.running" :key="job.jobId" :job="job">
            <DownloadJobRow :job="job" featured :pending="store.pending.has(job.jobId)" @control="store.control($event, job.jobId)" />
          </DownloadActivity>
          <DownloadActivity v-if="!groups.running.length" />
        </section>
        <section class="queue" aria-labelledby="queue-title">
          <h2 id="queue-title">{{ t('download.queue.title', { count: groups.waiting.length }) }}</h2>
          <ul v-if="groups.waiting.length">
            <li v-for="job in groups.waiting" :key="job.jobId">
              <DownloadJobRow :job="job" :pending="store.pending.has(job.jobId)" @control="store.control($event, job.jobId)" />
            </li>
          </ul>
          <p v-else class="empty">{{ t('download.queue.empty') }}</p>
        </section>
        <details class="history">
          <summary>{{ t('download.history.title', { count: store.historyCursor ? `${store.history.length}+` : store.history.length }) }}</summary>
          <button v-if="store.history.length" type="button" class="btn btn-sm more" :disabled="!store.canClearHistory" @click="clearDialog?.showModal()">
            {{ t(store.clearingHistory ? 'download.history.clearing' : 'download.history.clear') }}
          </button>
          <ul v-if="store.history.length">
            <li v-for="job in store.history" :key="job.jobId"><DownloadJobRow :job="job" :pending="false" history /></li>
          </ul>
          <p v-else class="empty">{{ t('download.history.empty') }}</p>
          <button v-if="store.historyCursor" type="button" class="btn btn-sm more" :disabled="store.loading" @click="store.loadMore()">{{ t('download.history.loadOlder') }}</button>
        </details>
        <dialog ref="clearDialog" class="modal clear-modal" aria-labelledby="clear-title" aria-describedby="clear-description">
          <div class="modal-box clear-box">
            <header class="clear-head">
              <span class="clear-icon" aria-hidden="true"><AppIcon name="slash" /></span>
              <h3 id="clear-title">{{ t('download.history.confirmTitle') }}</h3>
            </header>
            <p id="clear-description">{{ t('download.history.confirmDescription') }}</p>
            <form method="dialog" class="modal-action">
              <button class="btn btn-sm" autofocus>{{ t('download.history.keep') }}</button>
              <!-- 确认按钮不能提交表单：清空请求会让它立刻禁用，提交被中断后弹窗不会关闭。 -->
              <button type="button" class="btn btn-sm btn-error" :disabled="!store.canClearHistory" @click="clearHistory">
                {{ t(store.clearingHistory ? 'download.history.clearing' : 'download.history.confirm') }}
              </button>
            </form>
          </div>
        </dialog>
      </template>
    </div>
  </section>
</template>

<style scoped>
.downloads {
  --color-base-100: var(--surface); --color-base-200: var(--sidebar); --color-base-300: var(--surface-border);
  --network: light-dark(#096399, #79bffa); --installed: light-dark(#13764b, #6fd3a6);
  --danger: light-dark(#942e23, #ffb1a7);
  --color-base-content: var(--text); --color-primary: var(--network); --color-primary-content: var(--canvas);
  --size-field: 0.25rem; --radius-field: 0.45rem; --border: 1px; --depth: 0;
  --gutter: clamp(1rem, 2vw, 2rem); --edge: color-mix(in srgb, var(--muted) 23%, transparent);
  --panel: color-mix(in srgb, var(--canvas) 92%, transparent);
  --plot-tint: light-dark(#c6e7fa99, #25466670);
  position: relative; isolation: isolate; flex: 1; min-width: 0; block-size: 100%; min-block-size: 0;
}
.art { z-index: -1; }
.viewport { height: 100%; overflow: auto; background: color-mix(in srgb, var(--canvas) 80%, transparent); }
.downloads-header, .sources { display: flex; align-items: center; flex-wrap: wrap; gap: 0.75rem; }
.downloads-header { padding: 0.85rem var(--gutter); border-block-end: 1px solid var(--edge); background: var(--panel); }
.back svg { width: 1rem; transform: rotate(90deg); }
.download-icon { display: grid; place-items: center; width: 2.65rem; height: 2.65rem; border-radius: 0.65rem; color: var(--network); background: color-mix(in srgb, var(--network) 14%, transparent); }
.download-icon svg { width: 1.45rem; }
h1, h2, p { margin: 0; }
h1 { font-size: 1.4rem; line-height: 1.25; }
.overview, .empty { color: var(--muted); font-variant-numeric: tabular-nums; }
.overview { font-size: 0.8rem; }
.sources { margin-inline-start: auto; gap: 0.35rem; }
.sources a { color: var(--text); text-decoration: none; }
.queue { min-height: 26vh; }
h2, summary { padding: 1rem var(--gutter); font-size: 1.02rem; font-weight: 650; background: color-mix(in srgb, var(--surface) 56%, transparent); border-bottom: 1px solid var(--edge); }
summary { cursor: pointer; border-top: 1px solid var(--edge); }
ul { list-style: none; margin: 0; padding: 0; }
li + li { border-top: 1px solid var(--edge); }
.empty { padding: clamp(1.4rem, 5vh, 3.5rem) var(--gutter); text-align: center; font-size: 0.875rem; }
.more { margin: 0.8rem var(--gutter); }
/* 确认弹窗沿用 3DMigoto 启用对话框的结构：图标 + 标题、说明正文、取消在左确认在右。
   清空历史不可撤销，标题图标与确认按钮都使用页面的错误语义色。 */
.clear-box { background: var(--surface); color: var(--text); padding: 1.25rem 1.5rem 1.5rem; }
.clear-head { display: flex; align-items: center; gap: 0.625rem; margin-block-end: 0.75rem; }
.clear-head h3 { margin: 0; font-size: 1.0625rem; font-weight: 650; line-height: 1.35; }
.clear-icon {
  display: grid; place-items: center; flex: none; inline-size: 2rem; aspect-ratio: 1;
  border: 1px solid color-mix(in srgb, var(--danger) 30%, transparent);
  border-radius: 0.5rem;
  background: color-mix(in srgb, var(--danger) 12%, transparent);
  color: var(--danger);
}
.clear-icon svg { inline-size: 1.0625rem; block-size: 1.0625rem; }
.clear-box p { margin: 0; color: var(--muted); font-size: 0.875rem; line-height: 1.6; }
.clear-box .modal-action { margin-block-start: 1.25rem; }
/* 危险操作用描边加语义色文字，不覆盖 daisyUI 的 --btn-fg：
   深色主题下 --danger 是浅色，继承来的白色文字会压在上面无法辨认。 */
.clear-box .btn-error {
  border-color: color-mix(in srgb, var(--danger) 55%, transparent);
  background: color-mix(in srgb, var(--danger) 14%, transparent);
  color: var(--danger);
}
.clear-box .btn-error:hover {
  background: color-mix(in srgb, var(--danger) 24%, transparent);
}
.clear-box .btn-error:disabled {
  border-color: color-mix(in srgb, var(--danger) 25%, transparent);
  background: transparent;
  color: color-mix(in srgb, var(--danger) 55%, var(--muted));
}
@media (max-width: 35rem) { .sources { flex-basis: 100%; } }
</style>
