<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'
import 'daisyui/components/select.css'
import 'daisyui/components/toggle.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { configPublicationNotice, configReadOnlyNotice, handledFailure, storageVolumeNotice } from '@/diagnostics/operations'
import { usePreferencesStore, type Theme } from '@/stores/preferences'
import type { LogStoragePolicy } from '@/shared/diagnostics/log-storage'

const t = useUiText()
const preferences = usePreferencesStore()
const diagnostics = import.meta.client ? window.ssmt4Diagnostics : undefined
const canUpdate = import.meta.client && typeof window.ssmt4Desktop?.versionCheck === 'function'
const logEnabled = defineModel<boolean | undefined>('logEnabled', { required: true })
const busy = defineModel<boolean>('busy', { required: true })
const policy = shallowRef<LogStoragePolicy>()
const logError = ref('')
const logUnconfirmed = ref(false)
const themes = ['dark', 'light', 'system'] as const
const theme = computed({
  get: () => preferences.values.theme,
  set: (value: Theme) => { void preferences.update(['theme', value]) },
})

async function exchangeLog(enabled?: boolean) {
  if (!diagnostics || busy.value || (enabled !== undefined && !policy.value)) return
  busy.value = true
  if (!logUnconfirmed.value) logError.value = ''
  try {
    // 仅改写盘开关，保留宿主读取到的轮换、压缩及留存策略。
    const reply = enabled === undefined || !policy.value ? await diagnostics.storagePolicy()
      : await diagnostics.setStoragePolicy({ ...policy.value, enabled })
    if (!reply || 'error' in reply) throw reply
    policy.value = reply
    logEnabled.value = reply.enabled
    logError.value = ''
    logUnconfirmed.value = false
  } catch (cause) {
    const published = enabled !== undefined && configPublicationNotice(cause)
    if (published) {
      const actual = await diagnostics.storagePolicy().catch(() => null)
      policy.value = actual && !('error' in actual) ? actual : undefined
      logEnabled.value = policy.value?.enabled
      logUnconfirmed.value = !policy.value
    }
    const refused = enabled !== undefined && configReadOnlyNotice(cause)
    const notice = published || refused || storageVolumeNotice(cause)
      || (enabled === undefined ? 'settings.logs.readFailed' : 'onboarding.experience.logsSaveFailed')
    if (published || !logUnconfirmed.value)
      logError.value = handledFailure(enabled === undefined ? 'logs_storage_read' : 'logs_storage_save', cause, notice)
  } finally {
    busy.value = false
  }
}

async function toggleLogs(event: Event) {
  const input = event.target as HTMLInputElement
  await exchangeLog(input.checked)
  // 复选框先响应点击，再显示宿主回执所能确认的值。
  input.checked = logEnabled.value === true
}
onMounted(() => void exchangeLog())
</script>

<template>
  <div class="document-step setup-form">
    <header>
      <h1 id="experience-heading">{{ t('onboarding.steps.preferences') }}</h1>
      <p>{{ t('onboarding.experience.intro') }}</p>
    </header>
    <div class="setup-fields">
      <div class="setup-field">
        <div>
          <label class="setup-label" for="setup-theme">{{ t('settings.general.theme') }}</label>
          <p>{{ t('onboarding.experience.themeHelp') }}</p>
        </div>
        <select id="setup-theme" v-model="theme" class="select" :disabled="preferences.busy">
          <option v-for="value in themes" :key="value" :value="value">{{ t(`onboarding.experience.theme.${value}`) }}</option>
        </select>
      </div>
      <div class="setup-field">
        <div>
          <label class="setup-label" for="setup-update">{{ t('onboarding.experience.updates') }}</label>
          <p id="setup-update-help">{{ t('onboarding.experience.updateHelp') }}</p>
        </div>
        <input id="setup-update" type="checkbox" class="toggle toggle-primary" aria-describedby="setup-update-help"
          :checked="preferences.values.checkUpdatesOnStart" :disabled="!canUpdate || preferences.busy"
          @change="preferences.update(['checkUpdatesOnStart', ($event.target as HTMLInputElement).checked])" />
      </div>
    </div>
    <h2 class="setup-label">{{ t('onboarding.experience.privacy') }}</h2>
    <div class="setup-fields">
      <div class="setup-field">
        <div>
          <h2>{{ t('onboarding.experience.telemetry') }}</h2>
          <p>{{ t('onboarding.experience.telemetryHelp') }}</p>
        </div>
        <strong>{{ t('settings.logs.disabled') }}</strong>
      </div>
      <div class="setup-field">
        <div>
          <label class="setup-label" for="setup-logs">{{ t('settings.logs.writeFiles') }}</label>
          <p id="setup-logs-help">{{ t('onboarding.experience.logHelp') }}</p>
        </div>
        <input id="setup-logs" type="checkbox" aria-describedby="setup-logs-help" class="toggle toggle-primary"
          :checked="logEnabled === true" :indeterminate="logUnconfirmed" :disabled="!policy || busy" @change="toggleLogs" />
      </div>
    </div>
    <aside class="alert document-note" aria-labelledby="setup-privacy-note">
      <AppIcon name="shield" />
      <div>
        <strong id="setup-privacy-note">{{ t('onboarding.experience.noUpload') }}</strong>
        <p>{{ t('onboarding.experience.noUploadHelp') }}</p>
      </div>
    </aside>
    <p v-if="!diagnostics" class="setup-message">{{ t('settings.logs.desktopOnly') }}</p>
    <p v-else-if="busy" class="setup-message" role="status">{{ t('onboarding.experience.savingLogs') }}</p>
    <div v-if="logError" class="setup-message" role="status">
      <p>{{ t(logError) }}</p>
      <p v-if="logUnconfirmed">{{ t('configSave.unconfirmed') }}</p>
      <button type="button" class="btn btn-sm" :disabled="busy" @click="exchangeLog()">{{ t('configSave.readCurrent') }}</button>
    </div>
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped src="./setup-form.css"></style>
<style scoped>
/* 默认 select 宽度用于单独的输入行；这里限制在当前设置行。 */
.select { inline-size: min(100%, 11rem); }
</style>
