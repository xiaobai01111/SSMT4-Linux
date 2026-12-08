<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataBridge, PortableSettingsReply } from '@/desktop/metadata'

const props = defineProps<{
  bridge: Pick<MetadataBridge, 'exportPortableSettings' | 'choosePortableSettings' | 'verifyPortableSettings' | 'applyPortableSettings' | 'discardPortableSettings'>
  readBack: boolean
}>()
const emit = defineEmits<{ refresh: [] }>()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const codeInput = useTemplateRef<HTMLInputElement>('codeInput')
const cancelButton = useTemplateRef<HTMLButtonElement>('cancelButton')
const exportButton = useTemplateRef<HTMLButtonElement>('exportButton')
const importButton = useTemplateRef<HTMLButtonElement>('importButton')
const busy = ref(false)
const recoveryCode = ref('')
const candidate = ref('')
const preview = shallowRef<Extract<PortableSettingsReply, { status: 'preview' }>>()
const exported = shallowRef<Extract<PortableSettingsReply, { status: 'saved' | 'publishedUnsynced' }>>()
const message = ref<'cancelled' | 'exportError' | 'chooseError' | 'verifyError' | 'stale' | 'queued'>()
const validCode = computed(() => /^[a-f0-9]{64}$/i.test(recoveryCode.value.trim()))
let active = true

function discard(id: string) {
  if (id) void props.bridge.discardPortableSettings(id).catch(() => {})
}

onBeforeUnmount(() => {
  active = false
  discard(candidate.value)
})

function close() {
  if (busy.value) return
  const trigger = exported.value ? exportButton : importButton
  dialog.value?.close()
  discard(candidate.value)
  candidate.value = recoveryCode.value = ''
  exported.value = preview.value = undefined
  void nextTick(() => trigger.value?.focus())
}

async function choose(exporting: boolean) {
  if (busy.value || dialog.value?.open) return
  busy.value = true
  message.value = undefined
  try {
    const reply = await (exporting ? props.bridge.exportPortableSettings() : props.bridge.choosePortableSettings())
    const value = reply && 'value' in reply ? reply.value : undefined
    if (!active) {
      if (value?.status === 'selected') discard(value.id)
      return
    }
    if (value?.status === 'cancelled') {
      message.value = 'cancelled'
      return
    }
    if (value?.status === 'saved' || value?.status === 'publishedUnsynced') exported.value = value
    else if (value?.status === 'selected') candidate.value = value.id
    else {
      message.value = exporting ? 'exportError' : 'chooseError'
      return
    }
    await nextTick()
    dialog.value?.showModal()
  } catch {
    message.value = exporting ? 'exportError' : 'chooseError'
  } finally {
    busy.value = false
    await nextTick()
    if (!dialog.value?.open) (exporting ? exportButton : importButton).value?.focus()
    else if (candidate.value) codeInput.value?.focus()
    else cancelButton.value?.focus()
  }
}

async function submit() {
  if (busy.value || !candidate.value) return
  const applying = preview.value?.canApply === true
  if (!applying && (preview.value || !validCode.value)) return
  busy.value = true
  message.value = undefined
  const code = recoveryCode.value.trim().toLowerCase()
  recoveryCode.value = ''
  try {
    const reply = await (applying ? props.bridge.applyPortableSettings(candidate.value) : props.bridge.verifyPortableSettings(candidate.value, code))
    if (!active) return
    const value = reply && 'value' in reply ? reply.value : undefined
    if (!applying && value?.status === 'preview') {
      preview.value = value
      return
    }
    message.value = applying ? value?.status === 'queued' ? 'queued' : 'stale'
      : value?.status === 'stale' ? 'stale' : 'verifyError'
  } catch {
    message.value = applying ? 'stale' : 'verifyError'
  } finally {
    busy.value = false
    if (!active) {
      discard(candidate.value)
    } else if (applying || message.value === 'stale') {
      close()
      if (applying) emit('refresh')
    } else {
      await nextTick()
      if (preview.value) cancelButton.value?.focus()
      else codeInput.value?.focus()
    }
  }
}
</script>

<template>
  <section class="backup-panel" aria-labelledby="portable-settings-title">
    <div class="backup-body">
      <header class="backup-head">
        <div class="backup-head__title">
          <h3 id="portable-settings-title" class="backup-title">{{ t('dataRecovery.portable.title') }}</h3>
          <span class="badge badge-xs badge-soft badge-info">{{ t('dataRecovery.center.recovery.backupBadge') }}</span>
        </div>
        <div class="backup-actions">
          <button id="portable-settings-export" ref="exportButton" class="btn btn-xs" type="button"
            aria-describedby="portable-settings-scope" :disabled="busy" @click="choose(true)">
            <AppIcon name="download" />
            {{ t('dataRecovery.portable.export') }}
          </button>
          <button id="portable-settings-import" ref="importButton" class="btn btn-xs" type="button"
            aria-haspopup="dialog" aria-controls="portable-settings-dialog" aria-describedby="portable-settings-scope"
            :disabled="busy" @click="choose(false)">
            <AppIcon name="folder" />
            {{ t('dataRecovery.portable.import') }}
          </button>
        </div>
      </header>

      <div class="backup-notes">
        <p id="portable-settings-scope" class="backup-scope">{{ t('dataRecovery.portable.scope') }}</p>
        <p class="backup-separate">{{ t('dataRecovery.portable.separate') }}</p>
      </div>

      <p v-if="busy && !candidate && !exported" class="backup-wait" role="status">{{ t('dataRecovery.portable.wait') }}</p>
      <p v-if="message && message !== 'verifyError'" id="portable-settings-status" class="alert alert-soft backup-alert" role="status">
        {{ t(`dataRecovery.portable.${message}`) }}
      </p>
      <p v-if="readBack" id="portable-settings-readback" class="alert alert-soft alert-success backup-alert" role="status">
        {{ t('dataRecovery.portable.readBack') }}
      </p>
    </div>

    <dialog id="portable-settings-dialog" ref="dialog" class="modal" aria-labelledby="portable-settings-dialog-title"
      aria-describedby="portable-settings-dialog-help" @cancel.prevent="close">
      <div v-if="exported || candidate" class="modal-box portable-modal">
        <template v-if="exported">
          <h3 id="portable-settings-dialog-title" class="modal-title">
            {{ t(`dataRecovery.portable.${exported.status}`, { filename: exported.filename }) }}
          </h3>
          <p id="portable-settings-dialog-help" class="modal-note">{{ t('dataRecovery.portable.separate') }}</p>
          <code id="portable-settings-backup-code" class="recovery-code" tabindex="0">{{ exported.recoveryCode }}</code>
        </template>
        <template v-else-if="preview">
          <h3 id="portable-settings-dialog-title" class="modal-title">{{ t('dataRecovery.portable.preview') }}</h3>
          <p id="portable-settings-dialog-help" class="modal-note">{{ t('dataRecovery.portable.scope') }}</p>
          <div class="source-meta">
            <p class="source-id">{{ t('dataRecovery.portable.verifiedSource', { id: preview.sourceId }) }}</p>
            <p class="modal-note">{{ t('dataRecovery.portable.sourceTrust') }}</p>
          </div>
          <div class="compare-grid">
            <div id="portable-settings-current" class="compare-card">
              <h4 class="compare-title">{{ t('dataRecovery.portable.current') }}</h4>
              <template v-if="preview.currentHomeGameIds?.length && preview.currentHomeGameSelected !== null">
                <p>{{ t('dataRecovery.portable.list', { games: preview.currentHomeGameIds.join(', ') }) }}</p>
                <p>{{ t('dataRecovery.portable.selected', { game: preview.currentHomeGameSelected }) }}</p>
              </template>
              <p v-else class="modal-note">{{ t(preview.currentHomeGameIds === null ? 'dataRecovery.portable.currentUnavailable' : 'dataRecovery.portable.currentUnset') }}</p>
            </div>
            <div id="portable-settings-incoming" class="compare-card compare-card--incoming">
              <h4 class="compare-title">{{ t('dataRecovery.portable.incoming') }}</h4>
              <p>{{ t('dataRecovery.portable.list', { games: preview.homeGameIds.join(', ') }) }}</p>
              <p>{{ t('dataRecovery.portable.selected', { game: preview.homeGameSelected }) }}</p>
            </div>
          </div>
          <p class="modal-note">{{ t(preview.canApply ? 'dataRecovery.portable.confirmHelp' : 'dataRecovery.portable.readOnly') }}</p>
        </template>
        <template v-else>
          <h3 id="portable-settings-dialog-title" class="modal-title">{{ t('dataRecovery.portable.verify') }}</h3>
          <p id="portable-settings-dialog-help" class="modal-note">{{ t('dataRecovery.portable.sourceTrust') }}</p>
        </template>
        <form method="dialog" class="portable-form" @submit.prevent="submit">
          <label v-if="!preview && !exported" class="code-field" for="portable-settings-code">
            <span>{{ t('dataRecovery.portable.code') }}</span>
            <input id="portable-settings-code" ref="codeInput" v-model="recoveryCode" class="input code-input"
              type="password" maxlength="64" autocomplete="off" spellcheck="false" :disabled="busy">
          </label>
          <p v-if="busy" class="modal-note" role="status">{{ t('dataRecovery.portable.wait') }}</p>
          <p v-if="message === 'verifyError'" class="alert alert-soft alert-error backup-alert" role="alert">{{ t('dataRecovery.portable.verifyError') }}</p>
          <div class="modal-action portable-actions">
            <button id="portable-settings-cancel" ref="cancelButton" class="btn btn-sm" type="button" :disabled="busy" @click="close">
              {{ t(exported || (preview && !preview.canApply) ? 'dataRecovery.portable.close' : 'dataRecovery.portable.cancel') }}
            </button>
            <button v-if="!exported && !preview" id="portable-settings-verify" class="btn btn-sm btn-primary" type="submit"
              :disabled="busy || !validCode">{{ t('dataRecovery.portable.verify') }}</button>
            <button v-if="preview?.canApply" id="portable-settings-apply" class="btn btn-sm btn-primary" type="button"
              :disabled="busy" @click="submit">{{ t('dataRecovery.portable.apply') }}</button>
          </div>
        </form>
      </div>
    </dialog>
  </section>
</template>

<style scoped>
.backup-panel {
  background: transparent;
}

.backup-body {
  display: grid;
  gap: 0.4375rem;
  padding: 0.875rem var(--group-inset);
}

.backup-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

.backup-head__title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.backup-title {
  margin: 0;
  font-size: 0.875rem;
  font-weight: 600;
}

.backup-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
}

.backup-notes {
  display: grid;
  gap: 0.1875rem;
  max-inline-size: 56rem;
}

.backup-scope {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.backup-separate {
  color: var(--color-warning);
  font-size: 0.75rem;
  line-height: 1.45;
}

.backup-wait {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.backup-alert {
  font-size: 0.8125rem;
}

.portable-modal {
  display: grid;
  gap: 0.75rem;
  max-inline-size: min(40rem, calc(100vw - 2rem));
  padding: 1.25rem 1.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--text);
}

.modal-title {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}

.modal-note {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.recovery-code {
  display: block;
  padding: 0.625rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font: 0.8125rem/1.45 ui-monospace, monospace;
  overflow-wrap: anywhere;
  user-select: all;
}

.source-meta {
  display: grid;
  gap: 0.25rem;
  padding: 0.5625rem 0.75rem;
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.source-id {
  font-weight: 600;
}

.compare-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.625rem;
}

.compare-card {
  display: grid;
  gap: 0.25rem;
  padding: 0.6875rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}

.compare-card--incoming {
  border-color: color-mix(in srgb, var(--color-primary) 50%, var(--appearance-border));
}

.compare-title {
  margin: 0;
  font-size: 0.8125rem;
  font-weight: 650;
}

.portable-form {
  display: grid;
  gap: 0.625rem;
}

.code-field {
  display: grid;
  gap: 0.375rem;
  font-size: 0.8125rem;
  font-weight: 500;
}

.code-input {
  inline-size: 100%;
  font-family: ui-monospace, monospace;
}

.portable-actions {
  flex-wrap: wrap;
  margin: 0;
}

.portable-actions .btn:not(.btn-primary):enabled {
  background: var(--color-base-200);
  color: var(--text);
}

@media (max-width: 36rem) {
  .compare-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
