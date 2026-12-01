<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import { usePreferencesStore } from '@/stores/preferences'
import SettingsSwitch from '@/components/settings/shared/SettingsSwitch.vue'

const preferences = usePreferencesStore()
const flags = [
  { key: 'closeToTray', label: 'settings.desktop.closeToTray', description: 'settings.desktop.closeToTrayHelp' },
  { key: 'confirmExit', label: 'settings.desktop.confirmExit', description: 'settings.desktop.confirmExitHelp' },
] as const
const t = useUiText()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const autoStart = ref(false)
const busy = ref(true)
const autostartUnavailable = ref(false)
const readError = ref('')
const fallback = 'settings.desktop.autostartFailed'

useFeedbackNotice(() => {
  if (!desktop) return { type: 'info', title: t('settings.desktop.title'), text: t('settings.desktop.desktopOnly'), persistent: true }
  if (readError.value) return {
    type: 'error', title: t('settings.desktop.autostart'), text: t(readError.value),
    action: { label: t('settings.retry'), run: () => loadAutostart(), disabled: () => busy.value },
  }
})

async function loadAutostart(enabled?: boolean) {
  if (!desktop) return
  busy.value = true
  const previous = autoStart.value
  if (enabled !== undefined) autoStart.value = enabled
  try {
    const actual = enabled === undefined ? await desktop.autostart() : await desktop.autostart(enabled)
    if (typeof actual === 'object' && actual?.errorCode === 'AUTOSTART_UNAVAILABLE') {
      autoStart.value = false
      readError.value = ''
      autostartUnavailable.value = true
      return
    }
    if (typeof actual !== 'boolean') throw actual
    autoStart.value = actual
    readError.value = ''
  } catch (cause) {
    autoStart.value = previous
    const notice = cause === null ? fallback : handledFailure('system_autostart', cause, {
      notice: fallback, phase: enabled === undefined ? 'read' : 'save',
    })
    if (enabled === undefined) readError.value = notice
    else showNotification('error', t('settings.desktop.autostart'), t(notice))
  } finally {
    busy.value = false
  }
}
onMounted(() => loadAutostart())
</script>

<template>
  <AppearanceGroup :title="t('settings.desktop.title')">
    <SettingsSwitch
      control="autoStart" :label="t('settings.desktop.autostart')"
      :description="t(autostartUnavailable ? 'settings.desktop.autostartUnavailable' : 'settings.desktop.autostartHelp')"
      :checked="autoStart" :disabled="!desktop || busy || autostartUnavailable" @change="loadAutostart"
    />
    <SettingsSwitch
      v-for="flag in flags" :key="flag.key" :control="flag.key" :label="t(flag.label)" :description="t(flag.description)"
      :checked="preferences.values[flag.key]" :disabled="!desktop || preferences.busy" @change="preferences.update([flag.key, $event])"
    />
  </AppearanceGroup>
</template>

