<script setup lang="ts">
import { configPublicationNotice, configReadOnlyNotice, handledFailure, storageVolumeNotice } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'

const t = useUiText()
const bridge = import.meta.client ? window.ssmt4Preferences : undefined
const draft = ref('')
const configured = ref<boolean>()
const busy = ref(false)
const readError = ref('')
const unconfirmed = computed(() => readError.value === 'configSave.unconfirmed')
const tokenInput = useTemplateRef<HTMLInputElement>('tokenInput')
const invalid = ref(false)
const title = () => t('settings.github.token')

useFeedbackNotice(() => {
  if (!bridge) return { type: 'info', title: title(), text: t('settings.github.desktopOnly'), persistent: true }
  if (readError.value) return {
    type: unconfirmed.value ? 'warning' : 'error', title: title(), text: t(readError.value), persistent: unconfirmed.value,
    action: configured.value === undefined ? {
      label: t(unconfirmed.value ? 'configSave.readCurrent' : 'settings.retry'), run: () => access(), disabled: () => busy.value,
    } : undefined,
  }
})
useFeedbackNotice(() => invalid.value ? {
  type: 'error', title: title(), id: 'github-token-error', persistent: true,
  text: t('settings.github.invalidToken'),
} : undefined)

function save() {
  const input = tokenInput.value
  if (!input || busy.value) return
  // 读取有效性而不触发原生气泡；只将实际通过校验的值传给宿主。
  if (!input.validity.valid || input.value.length > input.maxLength) {
    invalid.value = true
    input.focus()
    return
  }
  void access(input.value)
}

// 已发布的操作清空草稿；已有令牌不会从助手回填到页面。
async function access(...args: [] | [string | null]) {
  if (!bridge || busy.value || (args.length && unconfirmed.value)) return
  busy.value = true
  const fallback = 'settings.github.accessFailed'
  try {
    const result = await bridge.githubToken(...args)
    if (typeof result !== 'boolean') throw result
    configured.value = result
    readError.value = ''
    if (args.length) {
      draft.value = ''
      invalid.value = false
    }
  } catch (cause) {
    const published = args.length && configPublicationNotice(cause)
    const refused = args.length && configReadOnlyNotice(cause)
    const notice = cause === null ? fallback : handledFailure('github_token', cause, {
      notice: published || refused || storageVolumeNotice(cause) || fallback, phase: args.length ? 'save' : 'read',
    })
    if (published) {
      draft.value = ''
      invalid.value = false
      const actual = await bridge.githubToken().catch(() => null)
      configured.value = typeof actual === 'boolean' ? actual : undefined
      readError.value = configured.value === undefined ? 'configSave.unconfirmed' : ''
    }
    if (args.length) showNotification(published ? 'warning' : 'error', title(), t(notice))
    else if (!unconfirmed.value) readError.value = notice
  } finally {
    busy.value = false
  }
}

onMounted(() => access())
</script>

<template>
  <AppearanceGroup title="GitHub" class="maintenance-settings">
    <form v-if="bridge" novalidate @submit.prevent="save">
      <label for="github-token">{{ title() }}</label>
      <p id="github-token-help">{{ t('settings.github.tokenHelp') }}</p>
      <div class="token-controls">
        <input id="github-token" ref="tokenInput" v-model.trim="draft" class="input input-sm" type="password" dir="ltr"
          autocomplete="off" spellcheck="false" maxlength="256" required pattern="[A-Za-z0-9_\-]+"
          :disabled="busy || unconfirmed" :aria-invalid="invalid" :aria-describedby="invalid ? 'github-token-help github-token-error' : 'github-token-help'"
          @input="invalid = false" />
        <button class="btn btn-sm btn-primary" type="submit" :disabled="busy || unconfirmed || !draft">{{ t('settings.github.save') }}</button>
        <button v-if="configured" class="btn btn-sm btn-ghost" type="button" :disabled="busy" @click="access(null)">{{ t('settings.github.clearToken') }}</button>
      </div>
      <p v-if="configured !== undefined" role="status">{{ t(configured ? 'settings.github.tokenConfigured' : 'settings.github.anonymousQuota') }}</p>
      <p v-else-if="unconfirmed" role="status">{{ t('configSave.unconfirmed') }}</p>
    </form>
  </AppearanceGroup>
</template>

<style scoped>
form { display: grid; gap: 0.5rem; padding-block: 0.75rem; }
label { font-size: 0.9375rem; font-weight: 600; }
p { margin: 0; color: var(--appearance-muted); font-size: 0.8125rem; }
.token-controls { display: flex; align-items: center; flex-wrap: wrap; gap: 0.5rem; }
input {
  min-inline-size: 0; max-inline-size: 100%;
  background-color: var(--canvas); color: var(--color-base-content);
  --input-color: color-mix(in srgb, var(--color-base-content) 50%, var(--canvas));
}
input:focus-within { --input-color: var(--appearance-accent); }
</style>
