<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/list.css'
import 'daisyui/components/modal.css'
import { handledFailure } from '@/diagnostics/operations'
import { errorText, replyValue, type GameDirectoryImport, type GameDirectoryUpdatePage, type GameInstallStatus } from '@/desktop/bridge'
import { formatBytes } from '@/features/downloads/jobs'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import { gameResultError, startGameDirectoryUpdate } from '@/features/games/maintenance'
import MeasuredProgress from '@/components/common/MeasuredProgress.vue'
import AppIcon from '@/components/icons/AppIcon.vue'

const props = defineProps<{
  status: GameInstallStatus, imported: GameDirectoryImport, gameName?: string,
  locked: boolean, execute: (action: () => Promise<void>) => Promise<void>,
}>()
const t = useUiText(), id = useId()
const bridge = window.ssmt4Desktop?.downloads
const pageSize = 100
const plan = computed(() => props.status.externalUpdate)
const active = computed(() => plan.value?.phase === 'checking' || plan.value?.phase === 'applying')
// 入口确认缺失也能检查：宿主可用已冻结的正规文件恢复它，不需要先改成另一个 EXE。
const online = computed(() => props.imported.state === 'ready' || props.imported.state === 'missingEntry')
// 直接取当前令牌的快照，不保留上一轮或已结束阶段的计数。
const progress = computed(() => active.value ? plan.value?.progress : undefined)
function byteProgress(done: number, total: number) {
  return t('game.update.progress.bytes', { done: formatBytes(done), total: formatBytes(total) })
}
const qualities = computed(() => {
  const keys = new Set<string>()
  for (const row of props.status.options?.releases ?? []) {
    if (row.channel === props.imported.channel) keys.add(row.quality)
  }
  return [...keys]
})
const choice = ref<string | null>(null)
const selected = computed<string | null>({
  get() {
    // 多画质不借用首装默认，只还原用户选择或此轮检查的画质。
    const key = choice.value ?? plan.value?.quality
    if (key != null && qualities.value.includes(key)) return key
    return qualities.value.length === 1 ? qualities.value[0]! : null
  },
  set(value) { choice.value = value },
})
function qualityName(key: string) {
  // 冻结计划仍可恢复；来源撤下画质名称时保留真实键。
  const names = props.status.options?.names?.qualities
  return (names && Object.hasOwn(names, key) && names[key]) || key || t('game.release.defaultQuality')
}

const offset = ref(0), attempt = ref(0), confirming = ref(false), pageError = ref('')
const resultOpen = ref(false)
const resultDialog = useTemplateRef<HTMLDialogElement>('resultDialog')
const reviewButton = useTemplateRef<HTMLButtonElement>('reviewButton')
const cancel = useTemplateRef<HTMLButtonElement>('cancel')
const page = shallowRef<GameDirectoryUpdatePage>()
const review = computed(() => plan.value?.phase === 'ready' || plan.value?.phase === 'interrupted')
const stageKey = computed(() => progress.value ? `game.update.progress.${progress.value.stage}`
  : review.value && !online.value ? 'game.update.blocked' : `game.update.${plan.value?.phase}`)
const resultError = computed(() => plan.value ? gameResultError(plan.value, t) : '')
const changes = computed(() => (plan.value?.added ?? 0) + (plan.value?.replaced ?? 0))
const hasFiles = computed(() => changes.value > 0 && (review.value || plan.value?.phase === 'complete'))
const listToken = computed(() => resultOpen.value && hasFiles.value ? plan.value?.token : undefined)
// 同一结果可回到原页；令牌或可访问性变更后不能再确认旧界面。
watch([() => plan.value?.token, active, () => props.imported.state], ([token], [previous]) => {
  if (token !== previous) offset.value = 0
  resultDialog.value?.close()
  dismissResult()
}, { flush: 'sync' })
watch(review, value => { if (!value) confirming.value = false })
watch(confirming, value => {
  if (!resultDialog.value?.open) return
  const target = value ? cancel.value : reviewButton.value
  target?.focus()
}, { flush: 'post' })

watch([listToken, offset, attempt], async ([token, start], _, onCleanup) => {
  page.value = undefined
  pageError.value = ''
  if (!token || !bridge) return
  let current = true
  onCleanup(() => { current = false })
  const { gameId } = props.status, { jobId } = props.imported
  try {
    const result = await replyValue(bridge.gameDirectoryUpdateFiles(gameId, jobId, token, start), 'game.update.filesFailed')
    if (current) page.value = result
  } catch (cause) {
    if (current) pageError.value = updateFailure(cause, 'game.update.filesFailed')
  }
}, { immediate: true })
useFeedbackNotice(() => pageError.value ? {
  type: 'error', title: t('game.update.title'), text: t(pageError.value),
  action: { label: t('game.common.retry'), run: () => { attempt.value++ } },
} : undefined)

const canCheck = computed(() => Boolean(bridge?.checkGameDirectoryUpdate && online.value && selected.value !== null && !props.locked))
const canApply = computed(() => Boolean(bridge?.applyGameDirectoryUpdate && online.value && !props.locked && review.value
  && page.value?.total === changes.value))
function updateFailure(cause: unknown, fallback: string) {
  return handledFailure('game_directory_update', cause, { notice: gameErrorKey(cause) ?? errorText(cause, fallback),
    gameId: props.status.gameId, taskId: props.imported.jobId })
}

function send(action: 'check' | 'apply') {
  if (!bridge || (action === 'check' ? !canCheck.value : !canApply.value || !confirming.value)) return
  const update = plan.value, quality = selected.value
  const target = { gameId: props.status.gameId, jobId: props.imported.jobId, gameName: props.gameName }
  const { gameId, jobId } = target
  const selection = action === 'check' ? { action, quality: quality!, previousToken: update?.token } : { action, token: update!.token }
  const unavailable = action === 'check' ? 'game.update.checkFailed' : 'game.update.applyFailed'
  confirming.value = false
  // 后台跟踪从真实受理开始；路由离开后仍等待同一令牌的终态而非把应答当作成功。
  void props.execute(async () => {
    try {
      await startGameDirectoryUpdate({ ...target, ...selection }, () => selection.action === 'check'
        ? bridge.checkGameDirectoryUpdate(gameId, jobId, selection.quality)
        : bridge.applyGameDirectoryUpdate(gameId, jobId, selection.token), { unavailable, t })
    } catch (cause) {
      showNotification('error', t('game.update.title'), t(updateFailure(cause, unavailable)))
    }
  })
}
function openResult() {
  confirming.value = false
  resultDialog.value?.showModal()
  resultOpen.value = true
}

function dismissResult() {
  // 原生 close 事件可能晚于下一次打开。
  if (resultDialog.value?.open) return
  resultOpen.value = false
  confirming.value = false
}
</script>

<template>
  <section v-if="online || plan" class="card card-border install-card" :aria-labelledby="`${id}-update`">
    <h3 :id="`${id}-update`" class="card-title">{{ t('game.update.title') }}</h3>
    <p v-if="online" class="editor-help">{{ t('game.update.hint') }}</p>
    <p v-if="online && !qualities.length && !plan" class="editor-help">{{ t('game.update.sourceUnavailable') }}</p>
    <div v-if="online && qualities.length" class="editor-fields">
      <label class="editor-field">{{ t('game.release.quality') }}
        <select v-model="selected" class="select select-sm" :disabled="locked">
          <option v-if="selected === null" disabled :value="null">{{ t('game.release.chooseQuality') }}</option>
          <option v-for="key in qualities" :key="key" :value="key">{{ qualityName(key) }}</option>
        </select>
      </label>
      <div class="editor-actions">
        <button type="button" class="btn btn-sm" :disabled="!canCheck" @click="send('check')">{{ t('game.update.check') }}</button>
      </div>
    </div>

    <template v-if="plan">
      <div class="update-summary">
        <div>
          <p role="status" class="update-stage" :data-phase="plan.phase">
            <span v-if="active" class="loading loading-spinner loading-xs" aria-hidden="true" />
            {{ t(stageKey) }}
          </p>
          <p v-if="plan.version" class="editor-help">{{ t('game.update.targetVersion') }} · <bdi class="technical">{{ plan.version }}</bdi></p>
        </div>
        <button v-if="!active" type="button" class="btn btn-sm" aria-haspopup="dialog" :aria-controls="`${id}-result`" @click="openResult">
          <AppIcon name="layers" />{{ t('game.update.viewResult') }}
        </button>
      </div>
      <!-- 只播报上面的阶段；读屏仍可主动访问计数和进度条。 -->
      <div v-if="progress" class="update-progress">
        <MeasuredProgress v-if="progress.total > 0" :label="t(stageKey)" :value="progress.completed" :total="progress.total"
          :value-text="progress.stage === 'downloading' ? byteProgress(progress.completed, progress.total)
            : t('game.update.progress.files', { done: progress.completed, total: progress.total })" />
        <template v-if="progress.currentFile">
          <p>{{ t('game.update.progress.currentFile') }}: <bdi class="break-all">{{ progress.currentFile }}</bdi></p>
          <MeasuredProgress v-if="progress.fileBytes !== undefined && progress.fileSize !== undefined && progress.fileSize > 0"
            :label="t('game.update.progress.currentFile')" :value="progress.fileBytes" :total="progress.fileSize"
            :value-text="byteProgress(progress.fileBytes, progress.fileSize)" />
        </template>
      </div>
      <dialog v-if="!active" :id="`${id}-result`" ref="resultDialog" class="modal update-dialog" :aria-labelledby="`${id}-result-title`"
        @close="dismissResult">
        <div class="modal-box result-box">
          <header class="result-heading">
            <div>
              <small>{{ t('game.update.title') }}</small>
              <h4 :id="`${id}-result-title`">{{ t('game.update.result') }}</h4>
            </div>
            <form method="dialog">
              <button class="btn btn-ghost btn-sm btn-square" :aria-label="t('game.common.close')" autofocus><AppIcon name="close" /></button>
            </form>
          </header>
          <div class="result-body">
            <div v-if="confirming" class="alert alert-warning alert-soft result-warning" role="group" :aria-labelledby="`${id}-confirm`">
              <strong :id="`${id}-confirm`">{{ t('game.update.question') }}</strong>
              <bdi class="technical">{{ imported.root }}</bdi>
              <p>{{ t('game.update.overwriteWarning') }}</p>
            </div>
            <template v-else>
              <div class="result-status">
                <p class="update-stage" :data-phase="plan.phase">{{ t(stageKey) }}</p>
                <p v-if="plan.phase === 'complete' && !changes" class="result-muted">{{ t('game.update.noChanges') }}</p>
                <p v-if="resultError" class="result-muted">{{ resultError }}</p>
              </div>
              <dl class="result-metrics">
                <div v-if="plan.version">
                  <dt>{{ t('game.update.targetVersion') }}</dt><dd><bdi class="technical">{{ plan.version }}</bdi></dd>
                </div>
                <div>
                  <dt>{{ t('game.release.quality') }}</dt><dd><bdi>{{ qualityName(plan.quality) }}</bdi></dd>
                </div>
                <div v-if="plan.version">
                  <dt>{{ t('game.update.transfer') }}</dt><dd class="technical">{{ formatBytes(plan.downloadBytes) }}</dd>
                </div>
              </dl>
              <section v-if="listToken" class="result-files" :aria-labelledby="`${id}-files`" :aria-busy="!page && !pageError">
                <div class="result-filehead">
                  <h5 :id="`${id}-files`">{{ t('game.update.changes') }}</h5>
                  <span class="result-muted">{{ t(plan.phase === 'complete' ? 'game.update.completedCounts' : 'game.update.counts',
                    { added: plan.added, replaced: plan.replaced }) }}</span>
                </div>
                <p v-if="!page && !pageError" role="status" class="result-muted">{{ t('game.update.loadingFiles') }}</p>
                <div v-else-if="pageError">
                  <button type="button" class="btn btn-sm" @click="attempt++">{{ t('game.common.retry') }}</button>
                </div>
                <ul v-else-if="page" class="list result-list" :aria-labelledby="`${id}-files`" tabindex="0">
                  <li v-for="item in page.items" :key="item.path" class="list-row">
                    <span class="badge badge-soft badge-xs" :class="item.kind === 'add' ? 'badge-success' : 'badge-warning'">{{ t(`game.update.${item.kind}`) }}</span>
                    <bdi class="technical">{{ item.path }}</bdi>
                  </li>
                </ul>
                <nav v-if="page && page.total > pageSize" class="result-page" :aria-label="t('game.update.changes')">
                  <span role="status">{{ t('game.update.fileRange', { from: offset + 1, to: offset + page.items.length, total: page.total }) }}</span>
                  <div class="editor-actions">
                    <button type="button" class="btn btn-sm" :disabled="offset === 0" @click="offset -= pageSize">{{ t('game.update.previousPage') }}</button>
                    <button type="button" class="btn btn-sm" :disabled="offset + pageSize >= page.total" @click="offset += pageSize">{{ t('game.update.nextPage') }}</button>
                  </div>
                </nav>
              </section>
            </template>
          </div>
          <footer class="result-footer">
            <template v-if="confirming">
              <button ref="cancel" type="button" class="btn btn-sm" @click="confirming = false">{{ t('game.common.cancel') }}</button>
              <button type="button" class="btn btn-sm btn-primary" :disabled="!canApply" @click="send('apply')">{{ t('game.update.confirm') }}</button>
            </template>
            <template v-else>
              <form method="dialog"><button class="btn btn-sm">{{ t('game.common.close') }}</button></form>
              <button v-if="review && online" ref="reviewButton" type="button" class="btn btn-sm btn-primary" :disabled="!canApply" @click="confirming = true">
                {{ t(plan.phase === 'interrupted' ? 'game.update.resume' : 'game.update.review') }}
              </button>
            </template>
          </footer>
        </div>
        <form method="dialog" class="modal-backdrop" aria-hidden="true"><button tabindex="-1">{{ t('game.common.close') }}</button></form>
      </dialog>
    </template>
  </section>
</template>

<style scoped>
.update-summary, .result-filehead, .result-page {
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .5rem .85rem;
}
.update-summary {
  padding: .65rem .8rem; border: 1px solid var(--book-rule); border-radius: var(--radius-box); background: var(--book-spine);
}
.update-stage { display: flex; align-items: baseline; gap: .5rem; margin: 0; font-size: .9rem; font-weight: 650; }
.update-stage::before { content: ''; flex: 0 0 .45rem; height: .45rem; border-radius: 50%; background: var(--stage-color, var(--book-mark)); }
.update-stage:has(.loading)::before { content: none; }
.update-stage[data-phase="complete"] { --stage-color: var(--color-success); }
.update-stage[data-phase="failed"] { --stage-color: var(--color-error); }
.update-summary svg, .result-heading svg { width: 1rem; height: 1rem; }
.update-progress { display: grid; gap: .25rem; font-size: .85rem; }
.update-progress p { margin: 0; }
.update-progress bdi, .update-summary bdi, .result-box { overflow-wrap: anywhere; }

.update-dialog { border: 0; }
/* 遮罩色由对话框提供，全屏按钮只接收关闭点击。 */
.modal-backdrop > button { background: transparent; border: 0; }
.result-box {
  display: grid; grid-template-rows: auto minmax(0, 1fr) auto;
  width: min(43rem, calc(100% - 1.5rem)); max-width: none; max-height: calc(100dvh - 1.5rem);
  padding: 0; overflow: hidden; border: 1px solid var(--book-rule); background: var(--book-paper); color: var(--book-ink);
}
.result-box :is(h4, h5, p, dl, dd, ul) { margin: 0; }
.result-heading, .result-footer { display: flex; gap: .5rem; padding: .85rem clamp(.8rem, 3vw, 1.35rem); }
.result-heading { justify-content: space-between; align-items: flex-start; border-bottom: 1px solid var(--book-rule); }
.result-heading h4 { font: 650 1.25rem/1.35 var(--book-type); }
.result-footer { flex-wrap: wrap; justify-content: flex-end; border-top: 1px solid var(--book-rule); background: var(--book-spine); }
/* 覆盖全局按钮继承的墨色，让主操作使用主题配对的文字色。 */
.result-footer .btn-primary:enabled { color: var(--btn-fg); }
.result-body { display: grid; align-content: start; gap: .9rem; overflow: auto; padding: .95rem clamp(.8rem, 3vw, 1.35rem); }
.result-status, .result-files, .result-warning { display: grid; align-items: start; gap: .45rem; min-inline-size: 0; }
.result-heading small, .result-muted, .result-metrics dt, .result-page { color: var(--book-muted); font-size: .8rem; }
.result-metrics { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: .5rem; }
.result-metrics > div { padding: .55rem .7rem; border: 1px solid var(--book-rule); border-radius: var(--radius-box); background: var(--book-spine); }
.result-metrics > :only-child { grid-column: 1 / -1; }
.result-metrics dd { font-weight: 650; }
.result-files h5 { font-size: .9rem; }
.result-list {
  max-block-size: min(34dvh, 19rem); overflow: auto; overscroll-behavior: contain; scrollbar-width: thin;
  padding: 0; border: 1px solid var(--book-rule); border-radius: var(--radius-box); background: var(--tile-bg);
}
.result-list .list-row { grid-template-columns: 6rem minmax(0, 1fr); align-items: start; gap: .5rem; padding: .55rem .7rem; }
.result-list bdi { min-inline-size: 0; user-select: text; }
@media (max-width: 31rem) {
  .result-metrics { grid-template-columns: minmax(0, 1fr); gap: .3rem; }
  .result-metrics > div { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: baseline; gap: .2rem .6rem; padding-block: .35rem; }
}
</style>
