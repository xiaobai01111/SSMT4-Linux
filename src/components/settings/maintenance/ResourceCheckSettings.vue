<script setup lang="ts">
import { storeToRefs } from 'pinia'
import { useResourceCheckStore } from '@/stores/resourceCheck'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/progress.css'
import 'daisyui/components/table.css'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { RuntimeUpdate, RuntimeUpdateAction } from '@/desktop/resourceUpdates'
import { showNotification } from '@/features/feedback/notifications'
import { resourceRows, rowSummary, statusKey, statusTone } from './resourceRows'

const t = useUiText()
const bridge = import.meta.client ? window.ssmt4Desktop?.resourceCheck : undefined
const runtimeUpdates = import.meta.client ? window.ssmt4Desktop?.runtimeUpdates : undefined
const runtime = shallowRef<RuntimeUpdate>()
const runtimeBusy = ref(false)
const runtimeError = ref('')
const runtimeVersionLabel = computed(() => {
  if (runtime.value?.status.verified === false) return 'resource.runtime.bundledVersion'
  return runtime.value?.status.restart ? 'resource.runtime.selectedVersion' : 'resource.localVersion'
})

async function updateRuntime(action: RuntimeUpdateAction) {
  if (!runtimeUpdates || runtimeBusy.value) return
  runtimeBusy.value = true
  runtimeError.value = ''
  // 主进程在检测或写入开始时撤下旧票据。页面继续展示本机状态和离线回滚资格。
  if (action !== 'status' && runtime.value?.preview) runtime.value = { status: runtime.value.status }
  try {
    const reply = await runtimeUpdates(action)
    if (reply && 'status' in reply) {
      runtime.value = reply
      // 手动切换使普通更新的旧比较失效，同版变更也必须重新核对本机选择。
      if (bridge && (action === 'apply' || action === 'rollback')) await run('read')
    } else runtimeError.value = reply?.error || t('resource.runtime.failed')
  } catch {
    runtimeError.value = t('resource.runtime.failed')
  } finally {
    runtimeBusy.value = false
  }
}

const store = useResourceCheckStore()
const { state, active, readFailure, comparison, finished, total, current } = storeToRefs(store)
const { run } = store

// 普通更新同样可能切换运行声明，重新获取可回滚状态并撤下任何独立预览。
watch(state, (report) => {
  if (report?.restartRequired) void updateRuntime('status')
})

const preview = computed(() => state.value?.preview ?? comparison.value)
const summary = computed(() => {
  const rows = resourceRows(state.value, preview.value, finished.value)
  // 只改本次展示的行，不改宿主的比较回执或冻结的资源键。
  const updating = current.value && rows.find(row => row.name === current.value)
  if (updating) updating.status = active.value ? 'syncing' : 'failed'
  return rowSummary(rows)
})
const subtitle = computed(() => {
  if (!bridge || !state.value || state.value.missing) return
  const { total, synced, pending } = summary.value
  return preview.value ? t('resource.summary.checked', { total, synced, pending }) : t('resource.summary.unchecked', { total })
})

const applying = computed(() => finished.value.size === total.value ? 'resource.registering' : 'resource.applying')
useFeedbackNotice(() => readFailure.value ? {
  type: 'error', title: t('resource.title'), text: readFailure.value, windowScope: true,
  action: { label: t('resource.retry'), run: () => run('read'), disabled: () => !!active.value },
} : undefined)

const count = computed(() => {
  const done = finished.value.size
  return total.value === undefined ? t('resource.processedCount', { n: done }) : t('resource.processedTotal', { done, total: total.value })
})
useInitialPageLoad(() => active.value === 'read')
onMounted(() => {
  if (runtimeUpdates) void updateRuntime('status')
  if (bridge) void run('read')
  else if (!runtimeUpdates) showNotification('info', t('resource.title'), t('resource.desktopOnly'))
})
</script>

<template>
  <SettingsForm class="maintenance-settings resource-check" :title="t('resource.title')" :subtitle="subtitle">
    <template v-if="bridge" #action>
      <div class="header-actions">
        <button type="button" class="btn btn-sm" :disabled="!!active || runtimeBusy" @click="run(state?.missing ? 'read' : 'check')">
          <AppIcon name="refresh" />{{ t(active === 'read' ? 'resource.loading' : active === 'check' ? 'resource.checking' :
            state?.missing ? 'resource.recheckDirectory' : 'resource.check') }}
        </button>
        <button v-if="!state?.missing" type="button" class="btn btn-sm btn-primary"
          :disabled="!!active || runtimeBusy || !state?.preview?.available" @click="run('apply')">
          <AppIcon name="download" />{{ t(active === 'apply' ? applying : 'resource.apply') }}
        </button>
        <!-- 目录丢失时只保留找回与全量拉取两条路径。 -->
        <button v-if="state?.missing" type="button" class="btn btn-sm btn-primary" :disabled="!!active || runtimeBusy || !state.sources.length" @click="run('restore')">
          <AppIcon name="download" />{{ t(active === 'restore' ? 'resource.restoring' : 'resource.restore') }}
        </button>
      </div>
    </template>
    <section v-if="runtimeUpdates" class="index-entry" aria-labelledby="runtime-update-heading" :aria-busy="runtimeBusy">
      <h3 id="runtime-update-heading"><AppIcon name="layers" />{{ t('resource.runtime.title') }}</h3>
      <dl v-if="runtime?.status.version">
        <div><dt>{{ t(runtimeVersionLabel) }}</dt><dd>{{ runtime.status.version }}</dd></div>
        <div v-if="runtime.preview"><dt>{{ t('resource.remoteVersion') }}</dt><dd>{{ runtime.preview.version }}</dd></div>
      </dl>
      <div v-if="runtime && (runtime.status.configured || runtime.status.rollback)" class="header-actions">
        <template v-if="runtime.status.configured">
          <button type="button" class="btn btn-sm" :disabled="runtimeBusy || !!active" @click="updateRuntime('check')">{{ t('resource.check') }}</button>
          <button type="button" class="btn btn-sm btn-primary" :disabled="runtimeBusy || !!active || !runtime.preview?.available"
            @click="updateRuntime('apply')">{{ t(runtime.status.held && runtime.preview?.available ? 'resource.runtime.reapply' : 'resource.apply') }}</button>
        </template>
        <button v-if="runtime.status.rollback" type="button" class="btn btn-sm" :disabled="runtimeBusy || !!active"
          @click="updateRuntime('rollback')">{{ t('resource.runtime.rollback') }}</button>
      </div>
      <template v-if="runtime?.preview?.available">
        <p v-if="runtime.status.held" role="status">{{ t('resource.runtime.held') }}</p>
        <p v-else-if="runtime.status.version === runtime.preview.version" role="status">{{ t('resource.runtime.revised') }}</p>
      </template>
      <p v-if="runtime?.status.sourceError" role="status">{{ runtime.status.sourceError }}</p>
      <p v-else-if="runtime && !runtime.status.configured" role="status">{{ t(runtime.status.worktree ? 'resource.runtime.worktree' : 'resource.runtime.noSource') }}</p>
      <p v-if="runtime?.status.verified === false" role="alert">{{ t('resource.runtime.unavailable') }} {{ runtime.status.error }}</p>
      <p v-if="runtime?.status.restart" role="status">{{ t('resource.runtime.restart') }}</p>
      <p v-if="runtimeError" role="alert">{{ runtimeError }}</p>
    </section>
    <p v-if="bridge && state?.missing && state.directory" class="resource-directory">
      {{ t('resource.missing.directory') }} <code><bdi>{{ state.directory }}</bdi></code>
    </p>
    <template v-if="bridge && !state?.missing">
      <div v-if="active === 'apply' || total !== undefined" class="overview-progress">
        <progress v-if="total !== undefined" class="progress progress-primary"
          :aria-label="t('resource.progress')" :value="finished.size" :max="total" />
        <span>{{ count }}</span>
        <bdi v-if="active === 'apply' && current">{{ current === 'resource' ? t('resource.index') : current }}</bdi>
      </div>
      <!-- 总索引与其余资源同属一份清单：做成一条汇总带，不再单独占一张卡。 -->
      <section v-if="summary.index" class="index-entry" aria-labelledby="resource-index-heading">
        <h3 id="resource-index-heading"><AppIcon name="layers" />{{ t('resource.index') }}</h3>
        <dl>
          <div><dt>{{ t('resource.localVersion') }}</dt><dd>{{ summary.index.local ?? '—' }}</dd></div>
          <template v-if="preview">
            <div><dt>{{ t('resource.remoteVersion') }}</dt><dd>{{ summary.index.remote ?? '—' }}</dd></div>
            <div><dt>{{ t('resource.syncStatus') }}</dt><dd class="badge badge-sm badge-soft" :class="statusTone(summary.index.status)">{{ t(statusKey[summary.index.status]) }}</dd></div>
          </template>
        </dl>
      </section>
      <div v-if="summary.groups.length" class="manifest-groups" role="group" :aria-label="t('resource.manifest')">
        <details v-for="group in summary.groups" :key="group.title" class="collapse resource-group" open>
          <summary class="collapse-title">
            <AppIcon name="chevron" /><strong>{{ t(group.title) }}</strong>
            <small>{{ t('resource.group.count', { n: group.rows.length }) }}</small>
            <span class="group-state">
              <small v-if="!preview">{{ t('resource.localVersion') }}</small>
              <span v-if="group.pending" class="badge badge-sm badge-soft badge-warning">{{ t('resource.status.pending') }} {{ group.pending }}</span>
              <span v-if="group.failed" class="badge badge-sm badge-soft badge-error">{{ t('resource.status.failed') }} {{ group.failed }}</span>
            </span>
          </summary>
          <div class="collapse-content">
            <table class="table table-sm" :class="{ 'local-only': !preview }" :aria-label="t(group.title)">
              <thead><tr>
                <th scope="col">{{ t('resource.items') }}</th><th scope="col">{{ t('resource.localVersion') }}</th>
                <template v-if="preview"><th scope="col">{{ t('resource.remoteVersion') }}</th><th scope="col">{{ t('resource.syncStatus') }}</th></template>
              </tr></thead>
              <tbody><tr v-for="row in group.rows" :key="row.name">
                <th scope="row"><bdi>{{ row.name.replace(/^Game\//, '') }}</bdi></th>
                <td>{{ row.local ?? '—' }}</td>
                <template v-if="preview">
                  <td>{{ row.remote ?? '—' }}</td>
                  <td><span class="badge badge-sm badge-soft" :class="statusTone(row.status)">{{ t(statusKey[row.status]) }}</span></td>
                </template>
              </tr></tbody>
            </table>
          </div>
        </details>
      </div>
    </template>
  </SettingsForm>
</template>

<style scoped>
.header-actions { display: flex; flex-wrap: wrap; gap: 0.5rem; }
.resource-directory { overflow-wrap: anywhere; }
h3, .index-entry dl, .index-entry dl > div, summary, .group-state { display: flex; flex-wrap: wrap; align-items: center; gap: .375rem .65rem; }
h3, dl, dd { margin: 0; }
h3, summary strong { font-size: 1rem; font-weight: 650; }
h3 svg, summary svg { flex: none; inline-size: 1.1rem; color: var(--appearance-accent); }
dt, small, thead { color: var(--appearance-muted); font-size: .8125rem; }
dd, .table td, .group-state { font-variant-numeric: tabular-nums; }
.overview-progress { display: grid; gap: 0.375rem; color: var(--appearance-muted); font-variant-numeric: tabular-nums; }
.progress { width: 100%; }

/* 总索引是一条汇总带：与页头同宽、与分组卡同底色，不再单独占一张卡。 */
.index-entry {
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .5rem 1.5rem;
  min-inline-size: 0; padding: .7rem var(--group-inset);
  border: 1px solid var(--appearance-border); border-radius: .625rem;
  background: var(--appearance-card);
}
.index-entry dl { gap: .35rem 1.5rem; font-size: .875rem; }
.index-entry dl > div { gap: .35rem .5rem; }

/* 两个分组等高：网格默认拉伸，卡内内容区吸收剩余高度。 */
.manifest-groups { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 24rem), 1fr)); gap: 1rem; }
.resource-group {
  display: flex; flex-direction: column;
  min-inline-size: 0; border: 1px solid var(--appearance-border); border-radius: .625rem;
  background: var(--appearance-card); overflow: hidden;
}
.collapse-title { min-block-size: 0; padding: .8rem var(--group-inset); cursor: pointer; }
summary:hover { background: var(--hover); }
summary:focus-visible { outline: 2px solid var(--focus); outline-offset: -2px; }
details:not([open]) summary svg { transform: rotate(-90deg); }
.group-state { margin-inline-start: auto; }
/* daisyUI 的 .collapse-content 以 grid 子项定位并限制最小高度；这里改为伸展占满卡片剩余空间。 */
.collapse-content { flex: 1; min-inline-size: 0; padding: 0; }
details[open] .collapse-content { border-block-start: 1px solid var(--appearance-border); }

/* 列宽固定：两张表的同名列才能对齐，状态列不再被最长徽标撑宽。 */
.table { width: 100%; }
.table :is(th, td) { padding: .45rem .5rem; text-align: start; white-space: normal; overflow-wrap: anywhere; }
.table tr > :first-child { padding-inline-start: var(--group-inset); }
.table tr > :last-child { padding-inline-end: var(--group-inset); }
.table thead th { white-space: nowrap; }
.table tbody tr:hover { background: var(--hover); }
.table.local-only :is(th, td):nth-child(2) { text-align: end; }
@container (min-width: 30rem) {
  .table:not(.local-only) :is(th, td):nth-child(2),
  .table:not(.local-only) :is(th, td):nth-child(3) { width: 9rem; }
  .table:not(.local-only) :is(th, td):nth-child(4) { width: 8.5rem; }
}
/* 状态列左对齐：徽标宽度不同也不会让列内文字参差。 */
.table :is(th, td):last-child { text-align: start; }
.badge { height: auto; min-height: 1.3rem; white-space: normal; text-align: center; }
@container (min-width: 20rem) {
  .table thead th, .table .badge { word-break: keep-all; overflow-wrap: normal; }
}
/* 未检测时列名已在组头可见，保留表头供读屏逐行关联本地版本。 */
.local-only thead { position: absolute; inline-size: 1px; block-size: 1px; overflow: hidden; clip-path: inset(50%); }
</style>
