<script setup lang="ts">
import { configPublicationNotice, configReadOnlyNotice, handledFailure, storageVolumeNotice } from '@/diagnostics/operations'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/input.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/status.css'
import 'daisyui/components/toggle.css'
import { showMessage, showNotification } from '@/features/feedback/notifications'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import { logStoragePacket, type LogStorageLimits, type LogStoragePolicy, type LogStorageRules } from '@/shared/diagnostics/logStorage'
import { useStorageStore } from '@/stores/storage/locations'

const t = useUiText()
const { bridge, openingViewer, openViewer } = useLogViewer()
const storage = useStorageStore()

const fields = [
  ['maxFileMiB', 'settings.logs.maxFileSize'],
  ['maxFileAgeSeconds', 'settings.logs.maxFileAge'],
  ['maxSessionMiB', 'settings.logs.maxSessionSize'],
  ['maxTotalMiB', 'settings.logs.maxTotalSize'],
  ['maxFiles', 'settings.logs.maxFiles'],
  ['maxDays', 'settings.logs.maxDays'],
] as const

// 清空数字输入时 Vue 会暂存字符串，校验通过后才形成可提交的策略。
type Limit = keyof LogStorageLimits
type Draft = Pick<LogStoragePolicy, 'enabled' | 'compress' | 'rawGameCapture'> & Record<Limit, number | string>
const draft = ref<Draft>()
const rules = shallowRef<LogStorageRules>()
const stage = ref<'reading' | 'ready' | 'saving' | 'read-error'>('reading')
const readError = ref('')
const edited = ref(false)
const title = () => t('settings.logs.storage')
// 表单只按写者声明的范围提供即时反馈，不能把范围写入策略。
const missingSize = computed(() => draft.value?.compress && rules.value
  && typeof draft.value.maxFileMiB === 'number' && draft.value.maxFileMiB < rules.value.minCompressedFileMiB)
const policy = computed(() => {
  const value = draft.value
  if (logStoragePacket(value) && !fields.some(([key]) => invalidField(key))) return value
})
const error = computed(() => {
  if (!edited.value) return
  if (missingSize.value) return 'settings.logs.compressionRequiresSize'
  if (!policy.value) return 'settings.logs.invalidLimit'
})

useFeedbackNotice(() => {
  if (!bridge) return { type: 'info', title: title(), text: t('settings.logs.desktopOnly'), persistent: true }
  if (readError.value) return {
    type: readError.value === 'configSave.unconfirmed' ? 'warning' : 'error', title: title(), text: t(readError.value),
    persistent: readError.value === 'configSave.unconfirmed',
    action: { label: t(readError.value === 'configSave.unconfirmed' ? 'configSave.readCurrent' : 'settings.retry'),
      run: () => exchange(), disabled: () => stage.value === 'reading' },
  }
})
useFeedbackNotice(() => error.value ? {
  type: 'error', title: title(), text: t(error.value), id: 'log-storage-error', persistent: true,
} : undefined)

function withinRange(key: Limit, value: unknown): value is number {
  const max = rules.value?.limits[key]
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && (max === undefined || value <= max)
}

function invalidField(key: Limit) {
  return !withinRange(key, draft.value?.[key]) || (key === 'maxFileMiB' && missingSize.value)
}

function fieldDescription(key: Limit) {
  const hint = rules.value ? `log-storage-${key}-hint` : ''
  return edited.value && invalidField(key) ? (hint + ' log-storage-error').trim() : hint || undefined
}

function formatMiB(value: number | string) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) return
  if (value === 0) return t('settings.logs.unlimited')
  return value >= 1024 ? `${(value / 1024).toFixed(1)} GiB` : `${value} MiB`
}

function formatDays(count: number) {
  return t(count === 1 ? 'settings.logs.oneDay' : 'settings.logs.days', { count })
}

function formatAge(value: number) {
  if (value % 86_400 === 0) return formatDays(value / 86_400)
  if (value % 3_600 === 0) return t('settings.logs.hours', { count: value / 3_600 })
  if (value % 60 === 0) return t('settings.logs.minutes', { count: value / 60 })
  return t('settings.logs.seconds', { count: value })
}

function fieldPreview(key: Limit, value: number | string) {
  if (!withinRange(key, value) || (key === 'maxFileMiB' && missingSize.value)) return
  if (value === 0) return t('settings.logs.unlimited')
  if (key === 'maxFileAgeSeconds') return formatAge(value)
  if (key === 'maxFiles') return t('settings.logs.plainTextCount', { count: value })
  if (key === 'maxDays') return formatDays(value)
  return formatMiB(value)
}

const overviewLimits = computed(() => {
  const value = draft.value
  return {
    total: value && withinRange('maxTotalMiB', value.maxTotalMiB) ? formatMiB(value.maxTotalMiB) : undefined,
    file: value && withinRange('maxFileMiB', value.maxFileMiB) ? formatMiB(value.maxFileMiB) : undefined,
    retention: value ? [fieldPreview('maxFiles', value.maxFiles), fieldPreview('maxDays', value.maxDays)] : [],
  }
})

async function exchange(next?: LogStoragePolicy) {
  if (!bridge || stage.value === 'saving') return
  stage.value = next ? 'saving' : 'reading'
  const notice = next ? 'settings.logs.saveFailed' : 'settings.logs.readFailed'
  try {
    // 首次读取不伪造默认值；保存后用写者返回的快照替换草稿。
    // 发送普通对象，避免把 Vue 的响应式代理交给 Electron 的跨进程序列化。
    const reply = next ? await bridge.setStoragePolicy({ ...next }) : await bridge.storagePolicy('form')
    if (!reply || 'error' in reply) throw reply
    if ('policy' in reply) {
      rules.value = { limits: reply.limits, minCompressedFileMiB: reply.minCompressedFileMiB }
      draft.value = { ...reply.policy }
    } else {
      // 旧版预加载把表单请求当作普通读取。没有范围时只校验传输形状，仍由原写者决定能否保存。
      if (!next) rules.value = undefined
      draft.value = { ...reply }
    }
    readError.value = ''
    edited.value = false
    stage.value = 'ready'
    if (next) showMessage('success', t('settings.logs.saved'))
  } catch (cause) {
    const published = next && configPublicationNotice(cause)
    const refused = next && configReadOnlyNotice(cause)
    const problem = published || refused || storageVolumeNotice(cause) || notice
    const message = cause === null ? problem : handledFailure(next ? 'logs_storage_save' : 'logs_storage_read', cause, problem)
    if (next) {
      if (published) {
        const actual = await bridge.storagePolicy().catch(() => null)
        draft.value = actual && !('error' in actual) ? { ...actual } : undefined
        readError.value = draft.value ? '' : 'configSave.unconfirmed'
        edited.value = false
      }
      // 普通保存失败保留草稿；已发布的回执只展示重新读到的值。
      stage.value = draft.value ? 'ready' : 'read-error'
      showNotification(published ? 'warning' : 'error', title(), t(message))
    } else {
      if (readError.value !== 'configSave.unconfirmed') readError.value = message
      stage.value = 'read-error'
    }
  }
}

function save() {
  if (policy.value) void exchange(policy.value)
}

useInitialPageLoad(() => Boolean(bridge) && stage.value === 'reading')
onMounted(() => {
  void storage.run('read')
  void exchange()
})
</script>

<template>
  <SettingsForm class="maintenance-settings log-settings" :title="t('settings.logs.title')" :subtitle="t('settings.logs.description')">
    <template v-if="bridge" #action>
      <button id="open-log-viewer" type="button" class="btn btn-sm" :disabled="openingViewer" @click="openViewer()">
        <span v-if="openingViewer" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <AppIcon v-else name="monitor" />{{ t('settings.logs.openViewer') }}
      </button>
    </template>

    <div v-if="storage.available" class="log-directory">
      <AppIcon name="folder" />
      <span class="log-directory__label">{{ t('settings.logs.directory') }}</span>
      <code class="log-directory__path"><bdi>{{ storage.snapshot?.active.logs ?? (storage.readFailure || t('settings.logs.loading')) }}</bdi></code>
      <span class="badge badge-xs badge-ghost log-directory__tag">{{ t('settings.logs.fixedDirectory') }}</span>
    </div>

    <div v-if="bridge && stage === 'reading'" class="empty-state" :class="{ 'initial-loading-hint': !draft }" role="status">
      <span class="loading loading-spinner loading-md" aria-hidden="true" />
      <p>{{ t('settings.logs.loading') }}</p>
    </div>

    <template v-if="draft">
      <section class="overview-stats" :aria-label="t('settings.logs.overview')">
        <div class="overview-stat">
          <span class="overview-icon" aria-hidden="true"><AppIcon name="layers" /></span>
          <div class="overview-meta">
            <span class="overview-label">{{ t('settings.logs.writeFiles') }}</span>
            <strong class="overview-value">
              <span class="status status-sm" :class="draft.enabled ? 'status-success' : 'status-neutral'" aria-hidden="true" />
              {{ t(draft.enabled ? 'settings.logs.enabled' : 'settings.logs.disabled') }}
            </strong>
          </div>
        </div>

        <div class="overview-stat">
          <span class="overview-icon" aria-hidden="true"><AppIcon name="box" /></span>
          <div class="overview-meta">
            <span class="overview-label">{{ t('settings.logs.totalLimit') }}</span>
            <strong class="overview-value tabular-nums">
              {{ overviewLimits.total ?? '—' }}
            </strong>
            <span class="overview-sub tabular-nums">
              {{ t('settings.logs.fileLimit', { size: overviewLimits.file ?? '—' }) }}
            </span>
          </div>
        </div>

        <div class="overview-stat">
          <span class="overview-icon" aria-hidden="true"><AppIcon name="shield" /></span>
          <div class="overview-meta">
            <span class="overview-label">{{ t('settings.logs.compression') }}</span>
            <strong class="overview-value">
              <span class="status status-sm" :class="draft.compress ? 'status-info' : 'status-neutral'" aria-hidden="true" />
              {{ t(draft.compress ? 'settings.logs.zipEnabled' : 'settings.logs.compressionOff') }}
            </strong>
            <span class="overview-sub tabular-nums">
              <template v-for="(preview, index) in overviewLimits.retention" :key="index">
                {{ index ? ' · ' : '' }}
                {{ preview ?? '—' }}
              </template>
            </span>
          </div>
        </div>
      </section>

      <form class="log-form" novalidate :aria-busy="stage === 'saving'" @input="edited = true" @submit.prevent="save">
        <section class="card card-border policy-card" aria-labelledby="log-storage-heading">
          <div class="card-body">
            <header class="section-head">
              <h3 id="log-storage-heading" class="section-title">{{ title() }}</h3>
              <span class="badge badge-sm badge-soft" :class="draft.enabled ? 'badge-success' : 'badge-ghost'">
                {{ t(draft.enabled ? 'settings.logs.enabled' : 'settings.logs.disabled') }}
              </span>
            </header>

            <div class="switch-grid">
              <div class="switch-tile">
                <div class="switch-tile__head">
                  <label for="log-storage-enabled">{{ t('settings.logs.writeFiles') }}</label>
                  <input
                    id="log-storage-enabled"
                    v-model="draft.enabled"
                    name="enabled"
                    type="checkbox"
                    role="switch"
                    class="toggle toggle-sm toggle-primary"
                    :disabled="stage === 'saving'"
                    aria-describedby="log-storage-enabled-hint"
                  >
                </div>
                <p id="log-storage-enabled-hint">{{ t('settings.logs.writeFilesHelp') }}</p>
              </div>

              <div class="switch-tile">
                <div class="switch-tile__head">
                  <label for="log-storage-compress">{{ t('settings.logs.zipArchives') }}</label>
                  <input
                    id="log-storage-compress"
                    v-model="draft.compress"
                    name="compress"
                    type="checkbox"
                    role="switch"
                    class="toggle toggle-sm toggle-primary"
                    :disabled="stage === 'saving'"
                    :aria-invalid="edited && !!missingSize"
                    :aria-describedby="edited && missingSize ? 'log-storage-compress-hint log-storage-error' : 'log-storage-compress-hint'"
                  >
                </div>
                <p id="log-storage-compress-hint">{{ t('settings.logs.zipArchivesHelp') }}</p>
              </div>
            </div>
          </div>
        </section>

        <div class="switch-tile">
          <div class="switch-tile__head">
            <label for="log-storage-rawGameCapture">{{ t('settings.logs.rawGameCapture') }}</label>
            <input
              id="log-storage-rawGameCapture"
              v-model="draft.rawGameCapture"
              name="rawGameCapture"
              type="checkbox"
              role="switch"
              class="toggle toggle-sm toggle-primary"
              :disabled="stage === 'saving'"
              aria-describedby="log-storage-rawGameCapture-hint"
            >
          </div>
          <p id="log-storage-rawGameCapture-hint">{{ t('settings.logs.rawGameCaptureHelp') }}</p>
        </div>

        <section class="card card-border policy-card" aria-labelledby="log-quota-heading">
          <div class="card-body">
            <header class="section-head">
              <h3 id="log-quota-heading" class="section-title">{{ t('settings.logs.quotas') }}</h3>
            </header>

            <div class="quota-grid" :class="{ 'quota-grid--dimmed': !draft.enabled }">
              <div v-for="[key, label] in fields" :key="key" class="quota-tile">
                <div class="quota-head">
                  <label class="quota-label" :for="`log-storage-${key}`">{{ t(label) }}</label>
                  <span class="badge badge-xs badge-ghost tabular-nums">
                    {{ fieldPreview(key, draft[key]) ?? '—' }}
                  </span>
                </div>
                <input
                  :id="`log-storage-${key}`"
                  v-model.number="draft[key]"
                  :name="key"
                  type="number"
                  min="0"
                  step="1"
                  required
                  class="input input-sm tabular-nums"
                  :class="{ 'input-error': edited && invalidField(key) }"
                  :max="rules?.limits[key]"
                  :disabled="stage === 'saving'"
                  :aria-invalid="edited && invalidField(key)"
                  :aria-describedby="fieldDescription(key)"
                >
                <small v-if="rules" :id="`log-storage-${key}-hint`">{{ t('settings.logs.range', { max: rules.limits[key].toLocaleString() }) }}</small>
              </div>
            </div>
          </div>
        </section>

        <div class="save-bar">
          <p class="save-note">{{ t('settings.logs.policyHelp') }}</p>
          <button id="log-storage-save" type="submit" class="btn btn-sm btn-primary" :disabled="stage === 'saving' || !policy">
            <span v-if="stage === 'saving'" class="loading loading-spinner loading-xs" aria-hidden="true" />
            {{ t(stage === 'saving' ? 'settings.logs.saving' : 'settings.logs.save') }}
          </button>
        </div>
      </form>
    </template>
  </SettingsForm>
</template>

<style scoped>
.log-settings {
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
}

.log-settings :deep(.btn:enabled) {
  color: var(--btn-fg);
}

.log-settings :deep(:disabled) {
  color: var(--appearance-muted);
  cursor: default;
}

.log-settings :deep(.btn-primary:disabled) {
  color: color-mix(in srgb, var(--color-primary-content) 78%, transparent);
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}

.log-settings svg {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

.log-directory {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem 0.625rem;
  min-inline-size: 0;
  padding: 0.75rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.log-directory__label {
  flex: none;
}

.log-directory__path {
  min-inline-size: 0;
  color: var(--text);
  font: 0.8125rem/1.4 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.log-directory__tag {
  margin-inline-start: auto;
  color: var(--appearance-muted);
}

.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 0.625rem;
  padding: 2.5rem 1rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--appearance-muted);
  font-size: 0.875rem;
  text-align: center;
}

.overview-stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.75rem;
}

.overview-stat {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  min-inline-size: 0;
  padding: 0.9375rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.overview-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  border-radius: 0.625rem;
  background: color-mix(in srgb, var(--appearance-accent) 15%, transparent);
  color: var(--appearance-accent);
}

.overview-icon svg {
  inline-size: 1.25rem;
  block-size: 1.25rem;
}

.overview-meta {
  display: grid;
  gap: 0.125rem;
  min-inline-size: 0;
}

.overview-label {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.overview-value {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  font-size: 1.0625rem;
  font-weight: 650;
  line-height: 1.3;
  overflow-wrap: anywhere;
}

.overview-sub {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.log-form {
  display: grid;
  gap: 1rem;
  min-inline-size: 0;
}

.policy-card {
  border-color: var(--appearance-border);
  background: var(--appearance-card);
}

.policy-card .card-body {
  display: grid;
  gap: 0.875rem;
  padding: 1.125rem var(--group-inset);
}

.section-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

.section-title {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}

.section-title::before {
  content: '';
  inline-size: 0.22rem;
  block-size: 1.05em;
  border-radius: 1rem;
  background: var(--appearance-accent);
}

.switch-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.75rem;
}

.switch-tile,
.quota-tile {
  display: grid;
  align-content: start;
  gap: 0.4375rem;
  min-inline-size: 0;
  padding: 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.switch-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}

.switch-tile__head label {
  font-size: 0.9375rem;
  font-weight: 600;
  cursor: pointer;
}

.switch-tile p {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.quota-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.75rem;
  transition: opacity 0.15s;
}

.quota-grid--dimmed {
  opacity: 0.72;
}

.quota-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem;
}

.quota-label {
  font-size: 0.8125rem;
  font-weight: 600;
}

.quota-tile .input {
  inline-size: 100%;
  min-inline-size: 0;
  color: inherit;
  background: var(--color-base-100);
}

.quota-tile small {
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.save-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 1rem;
  padding: 0.875rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.save-note {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.save-bar .btn {
  margin-inline-start: auto;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.badge {
  white-space: nowrap;
}

@container (max-width: 51rem) {
  .quota-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@container (max-width: 34rem) {
  .overview-stats,
  .switch-grid,
  .quota-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .quota-grid {
    transition: none;
  }
}
</style>
