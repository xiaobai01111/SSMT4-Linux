<script setup lang="ts">
import { configPublicationNotice, configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { showMessage, showNotification } from '@/features/feedback/notifications'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import 'daisyui/components/select.css'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { useInitialPageLoad } from '@/composables/useNavigationProgress'
import type { DownloadLimits } from '@/desktop/bridge'
import { downloadDraft, downloadLimitBounds, parseDownloadDraft, type DownloadDraft } from '@/features/downloads/limitsForm'

const fields = [
  { key: 'activeTasks', label: 'download.config.activeTasks', hint: 'download.config.activeTasksHint' },
  { key: 'connections', label: 'download.config.connections', hint: 'download.config.connectionsHint' },
  { key: 'perFile', label: 'download.config.perFile', hint: 'download.config.perFileHint' },
  { key: 'rate', label: 'download.config.rate', hint: 'download.config.rateHint' },
  { key: 'networkTimeoutSeconds', label: 'download.config.networkTimeout', hint: 'download.config.networkTimeoutHint' },
] as const

const t = useUiText()
const bridge = import.meta.client ? window.ssmt4Desktop?.downloadConfig : undefined
const draft = ref<DownloadDraft | null>(null)
const parsed = computed(() => draft.value && parseDownloadDraft(draft.value))
type Stage = 'ready' | 'reading' | 'saving' | 'read-error'
const stage = ref<Stage>('ready')
const readError = ref('')
const busy = computed(() => stage.value === 'reading' || stage.value === 'saving')
const edited = ref(false)
// 宿主拒绝的并发组合绑定当前两项输入，修改其中一项后再按新草稿提交。
const concurrencyIssue = ref('')
const invalidField = computed(() => concurrencyIssue.value ? 'activeTasks' : parsed.value?.field)
const validation = computed(() => {
  if (concurrencyIssue.value) return concurrencyIssue.value
  const issue = parsed.value
  if (!edited.value || !issue?.error) return
  // 刚选自定义时先留出填写地址的机会，空表单仍不可提交。
  if (issue.field === 'proxyAddress') return draft.value?.proxyAddress ? t(issue.error) : undefined
  return t(issue.error, downloadLimitBounds[issue.field])
})
const title = () => t('download.config.title')

useFeedbackNotice(() => {
  if (!bridge) return { type: 'info', title: title(), text: t('download.config.desktopOnly'), persistent: true }
  if (readError.value) return {
    type: 'error', title: title(), text: t(readError.value),
    action: { label: t('download.action.retry'), run: () => exchange(), disabled: () => busy.value },
  }
})
useFeedbackNotice(() => validation.value ? {
  type: 'error', title: title(), text: validation.value, id: 'download-error', persistent: true,
} : undefined)

function showSnapshot(reply: DownloadLimits) {
  draft.value = downloadDraft(reply)
  readError.value = ''
  edited.value = false
  concurrencyIssue.value = ''
  stage.value = 'ready'
}

async function exchange(limits?: DownloadLimits) {
  if (!bridge || busy.value) return
  stage.value = limits ? 'saving' : 'reading'
  const fallback = limits ? 'download.config.saveFailed' : 'download.config.readFailed'
  try {
    // 两个操作都以原生端返回的快照为准。读取前不造默认值，写入失败也不覆盖草稿。
    const reply = limits ? await bridge.save(limits) : await bridge.read()
    if (!reply) throw reply
    if ('error' in reply) {
      if (!limits || reply.errorCode !== 'DOWNLOAD_TASKS_EXCEED_CONNECTIONS') throw reply
      concurrencyIssue.value = handledFailure('downloads_config_save', reply, t('download.config.validation.activeTasksExceedConnections'))
      stage.value = 'ready'
      return
    }
    showSnapshot(reply)
    if (limits) showMessage('success', t('download.config.saved'))
  } catch (cause) {
    const published = limits && configPublicationNotice(cause)
    const problem = published || (limits && configReadOnlyNotice(cause)) || fallback
    const message = cause === null ? problem : handledFailure(limits ? 'downloads_config_save' : 'downloads_config_read', cause, problem)
    if (limits) {
      if (published) {
        const actual = await bridge.read().catch(() => null)
        if (actual && !('error' in actual)) showSnapshot(actual)
        else {
          draft.value = null
          readError.value = 'configSave.unconfirmed'
          stage.value = 'read-error'
        }
      } else stage.value = 'ready'
      showNotification(published ? 'warning' : 'error', title(), t(message))
    } else {
      readError.value = message
      stage.value = 'read-error'
    }
  }
}

function edit(field: Exclude<keyof DownloadDraft, 'proxyMode'>, event: Event) {
  if (!draft.value || busy.value) return
  // 不用 number 类型的 v-model：它会提前转换为浮点数，丢掉原始输入。
  if (field === 'activeTasks' || field === 'connections') concurrencyIssue.value = ''
  draft.value[field] = (event.target as HTMLInputElement).value
  edited.value = true
}

function save() {
  // 用表单提交处理回车；与按钮共用同一个校验结果，不能绕过客户端校验。
  if (!concurrencyIssue.value && parsed.value?.limits) void exchange(parsed.value.limits)
}
useInitialPageLoad(() => stage.value === 'reading')
onMounted(() => exchange())
</script>

<template>
  <SettingsForm class="maintenance-settings" :title="title()" :subtitle="t('download.config.restartHint')">
    <p v-if="stage === 'reading'" :class="{ 'initial-loading-hint': !draft }" role="status">{{ t('download.action.loading') }}</p>
    <SettingsPageSkeleton v-if="!draft && stage === 'reading'" inline :rows="2" />
    <form v-if="draft" novalidate :aria-busy="busy" @submit.prevent="save">
      <AppearanceGroup :title="t('download.config.limits')">
        <AppearanceRow v-for="field in fields" :key="field.key" :control="`download-${field.key}`" :label="t(field.label)" :description="t(field.hint, downloadLimitBounds[field.key])">
          <input
            :id="`download-${field.key}`" class="input input-sm" :name="field.key" :value="draft[field.key]"
            :type="field.key === 'rate' ? 'text' : 'number'" :inputmode="field.key === 'rate' ? 'decimal' : 'numeric'"
            :min="field.key === 'rate' ? undefined : downloadLimitBounds[field.key].min"
            :max="field.key === 'rate' ? undefined : downloadLimitBounds[field.key].max" :step="field.key === 'rate' ? undefined : 1"
            :aria-invalid="!!validation && invalidField === field.key" :disabled="busy"
            :aria-describedby="`download-${field.key}-hint` + (validation && invalidField === field.key ? ' download-error' : '')"
            @input="edit(field.key, $event)"
          >
        </AppearanceRow>
      </AppearanceGroup>
      <AppearanceGroup :title="t('download.config.proxy')">
        <AppearanceRow control="download-proxy" :label="t('download.config.proxyMode')" :description="t('download.config.proxyHint')">
          <select
            id="download-proxy" v-model="draft.proxyMode" class="select select-sm" name="proxyMode" :disabled="busy"
            aria-describedby="download-proxy-hint"
          >
            <option value="system">{{ t('download.config.proxySystem') }}</option>
            <option value="direct">{{ t('download.config.proxyDirect') }}</option>
            <option value="custom">{{ t('download.config.proxyCustom') }}</option>
          </select>
        </AppearanceRow>
        <AppearanceRow
          v-if="draft.proxyMode === 'custom'" control="download-address"
          :label="t('download.config.proxyAddress')" :description="t('download.config.proxyAddressHint')"
        >
          <input
            id="download-address" class="input input-sm" name="proxyAddress" :value="draft.proxyAddress" :disabled="busy"
            type="url" placeholder="http://127.0.0.1:7890" autocomplete="off" spellcheck="false" required
            :aria-invalid="!!validation && invalidField === 'proxyAddress'"
            :aria-describedby="'download-address-hint' + (validation && invalidField === 'proxyAddress' ? ' download-error' : '')"
            @input="edit('proxyAddress', $event)"
          >
        </AppearanceRow>
      </AppearanceGroup>
      <div class="maintenance-row">
        <button id="download-save" type="submit" class="btn btn-sm btn-primary" :disabled="busy || !!concurrencyIssue || !parsed?.limits">
          {{ t(stage === 'saving' ? 'download.config.saving' : 'download.config.save') }}
        </button>
      </div>
    </form>
  </SettingsForm>
</template>

<style scoped>
.appearance-group + .appearance-group { margin-block-start: 1rem; }
select, input { inline-size: 100%; min-inline-size: 0; color: inherit; font-variant-numeric: tabular-nums; }
button[type='submit'] { margin-inline-start: auto; }
</style>
