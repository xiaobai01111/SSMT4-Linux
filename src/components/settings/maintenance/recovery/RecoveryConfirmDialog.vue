<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataAction, MetadataItem, MetadataStatus } from '@/desktop/bridge'

export type RecoveryConfirmationMode = 'plan' | 'fullBackup' | 'rebuild' | 'rebuildBrowserProfile' | 'restart' | 'safeRepair'

type RebuildItem = NonNullable<MetadataStatus['rebuild']>['items'][number]
type ProfileItem = NonNullable<MetadataStatus['browserProfileRebuild']>['items'][number]

const props = defineProps<{
  confirmation?: RecoveryConfirmationMode
  choices: { item: MetadataItem, action: MetadataAction }[]
  rebuildChoices: { item: RebuildItem, number: number }[]
  profileChoices: { item: ProfileItem, number: number }[]
  previousPlan: boolean
  publicOnlyPlan: boolean
  canSubmit: boolean
  label: (group: string, value: string) => string
  directionLabel: (item: MetadataItem, action: MetadataAction) => string
  previousImpact: (item: MetadataItem) => string
  publicOnlyRestore: (item: MetadataItem) => boolean
  reasonText: (reason: string) => string
}>()

const emit = defineEmits<{
  dismiss: []
  confirm: []
}>()

const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('recoveryDialog')

const confirmationCopy: Record<RecoveryConfirmationMode, { title: string, help: string, submit: string }> = {
  plan: { title: 'confirmPlan', help: 'planHelp', submit: 'plan' },
  fullBackup: { title: 'fullBackup.confirm', help: 'fullBackup.confirmHelp', submit: 'fullBackup.save' },
  rebuild: { title: 'rebuild.confirm', help: 'rebuild.confirmHelp', submit: 'rebuild.save' },
  rebuildBrowserProfile: { title: 'browserProfile.confirm', help: 'browserProfile.confirmHelp', submit: 'browserProfile.save' },
  restart: { title: 'restart', help: 'restartHelp', submit: 'restart' },
  safeRepair: { title: 'safeRepair.confirm', help: 'safeRepair.scope', submit: 'safeRepair.action' },
}

const describedBy = computed(() => [
  'metadata-confirm-help',
  props.previousPlan && 'metadata-previous-plan-help',
  props.confirmation === 'fullBackup' && 'metadata-full-backup-confirm-impact',
  props.publicOnlyPlan && 'metadata-public-only-plan-help',
  props.confirmation === 'plan' && props.choices.some(({ item }) => item.receiptGroup) && 'metadata-receipt-plan-help',
].filter(Boolean).join(' '))

// 由父级在切换确认模式后显式调用开关，避免同 tick 关闭再重开同名弹窗时跳过监听。
function showModal() {
  if (!dialog.value?.open) dialog.value?.showModal()
}

function close() {
  dialog.value?.close()
}

defineExpose({ showModal, close })

function handleDismiss() {
  close()
  emit('dismiss')
}

function handleConfirm() {
  close()
  emit('confirm')
}
</script>

<template>
  <dialog id="metadata-confirmation" ref="recoveryDialog" class="modal" aria-labelledby="metadata-confirm-title"
    :aria-describedby="describedBy" @cancel.prevent="handleDismiss">
    <div v-if="confirmation" class="modal-box confirm-box">
      <header class="confirm-head">
        <span class="confirm-icon" :class="confirmation === 'plan' ? 'confirm-icon--primary' : 'confirm-icon--warn'" aria-hidden="true">
          <AppIcon :name="confirmation === 'restart' ? 'refresh' : 'shield'" />
        </span>
        <h3 id="metadata-confirm-title" class="confirm-title">
          {{ t(`dataRecovery.${confirmationCopy[confirmation].title}`) }}
        </h3>
      </header>

      <p id="metadata-confirm-help" class="confirm-help">
        {{ t(`dataRecovery.${confirmationCopy[confirmation].help}`) }}
      </p>

      <p v-if="previousPlan" id="metadata-previous-plan-help" class="alert alert-soft alert-warning recovery-alert">
        {{ t('dataRecovery.previousPlanHelp') }}
      </p>
      <p v-if="publicOnlyPlan" id="metadata-public-only-plan-help" class="alert alert-soft alert-warning recovery-alert">
        {{ t('dataRecovery.publicOnly.impact') }}
      </p>
      <p v-if="confirmation === 'plan' && choices.some(({ item }) => item.receiptGroup)" id="metadata-receipt-plan-help" class="confirm-help">
        {{ t('dataRecovery.receipt.planHelp') }}
      </p>

      <ul v-if="confirmation === 'plan'" class="confirm-list">
        <li v-for="{ item, action } in choices" :key="item.id" class="confirm-item" :data-source="item.source ?? 'trusted'">
          <strong :class="action === 'restore' ? 'confirm-dir--restore' : action === 'accept' ? 'confirm-dir--accept' : undefined">{{ directionLabel(item, action) }}</strong> — {{ label('kind', item.kind) }}: <code class="confirm-key"><bdi>{{ item.key }}</bdi></code>
          <p v-if="action === 'restore' && item.kind === 'installed-game'" class="detail-line">{{ t('dataRecovery.gameEvidence.restoreScope') }}</p>
          <p v-if="item.source === 'previous'" class="detail-line detail-line--warn" data-previous-impact>{{ previousImpact(item) }}</p>
          <p v-if="item.source === 'previous' && item.fields.length" class="detail-line">
            <strong>{{ t('dataRecovery.fields', { n: item.fields.length }) }}</strong> <code class="confirm-key"><bdi>{{ item.fields.join(' · ') }}</bdi></code>
          </p>
          <p v-if="action === 'restore' && publicOnlyRestore(item) && item.needsConfiguration?.length"
            class="detail-line detail-line--warn" data-public-only-roles>
            <strong>{{ t('dataRecovery.publicOnly.roles') }}</strong> <bdi>{{ item.needsConfiguration.join(' · ') }}</bdi>
          </p>
        </li>
      </ul>

      <p v-else-if="confirmation === 'fullBackup'" id="metadata-full-backup-confirm-impact" class="alert alert-soft alert-warning recovery-alert">
        {{ t('dataRecovery.fullBackup.impact') }}
      </p>

      <template v-else-if="confirmation === 'rebuild'">
        <p class="confirm-help">{{ t(rebuildChoices.length ? 'dataRecovery.rebuild.schema' : 'dataRecovery.rebuild.schemaOnly') }}</p>
        <ul v-if="rebuildChoices.length" class="confirm-list">
          <li v-for="{ item, number } in rebuildChoices" :key="item.id" class="confirm-item">
            {{ t('dataRecovery.rebuildReceipt.item', { n: number, kind: label('kind', item.kind) }) }}
            — <code class="confirm-key"><bdi>{{ item.key }}</bdi></code>
          </li>
        </ul>
      </template>

      <ul v-else-if="confirmation === 'rebuildBrowserProfile'" class="confirm-list">
        <li v-for="{ item, number } in profileChoices" :key="item.id" class="confirm-item">
          {{ t('dataRecovery.rebuildReceipt.item', { n: number, kind: label('kind', item.kind) }) }}
          — <code class="confirm-key"><bdi>{{ item.origin }}</bdi></code>
          <bdi v-if="item.reason"> · {{ reasonText(item.reason) }}</bdi>
        </li>
      </ul>

      <form method="dialog" class="modal-action confirm-actions" @submit.prevent="handleConfirm">
        <button id="metadata-confirm-back" type="button" class="btn btn-sm" autofocus @click="handleDismiss">
          {{ t('dataRecovery.goBack') }}
        </button>
        <button id="metadata-confirm" type="submit" class="btn btn-sm"
          :class="confirmation === 'fullBackup' ? 'btn-warning' : 'btn-primary'" :disabled="!canSubmit">
          {{ t(`dataRecovery.${confirmationCopy[confirmation].submit}`) }}
        </button>
      </form>
    </div>
  </dialog>
</template>

<style scoped>
.confirm-box {
  display: grid;
  gap: 0.75rem;
  max-inline-size: min(35rem, calc(100vw - 2rem));
  padding: 1.25rem 1.375rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
  color: var(--text);
}

#metadata-confirmation::backdrop {
  background: color-mix(in srgb, #000 45%, transparent);
  backdrop-filter: blur(3px);
}

.confirm-head {
  display: flex;
  align-items: center;
  gap: 0.75rem;
}

.confirm-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.125rem;
  block-size: 2.125rem;
  border-radius: 0.5rem;
}

.confirm-icon--primary {
  background: color-mix(in srgb, var(--color-primary) 15%, transparent);
  color: var(--appearance-accent);
}

.confirm-icon--warn {
  background: color-mix(in srgb, var(--color-warning) 16%, transparent);
  color: var(--color-warning);
}

.confirm-title {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}

.confirm-help,
.recovery-alert {
  font-size: 0.8125rem;
  line-height: 1.5;
}

.confirm-help {
  color: var(--appearance-muted);
}

.confirm-list {
  display: grid;
  gap: 0.375rem;
  max-block-size: 14rem;
  overflow-y: auto;
  margin: 0;
  padding: 0.5rem;
  list-style: none;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  scrollbar-width: thin;
}

.confirm-item {
  padding: 0.4375rem 0.625rem;
  border: 1px solid var(--appearance-border);
  border-radius: calc(var(--radius-field) - 0.125rem);
  background: var(--appearance-card);
  font-size: 0.8125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.detail-line {
  margin-block-start: 0.25rem;
  color: var(--text);
}

.detail-line--warn {
  color: var(--color-warning);
}

.confirm-dir--restore { color: var(--appearance-accent); }
.confirm-dir--accept { color: var(--color-warning); }
.confirm-key { font: 0.75rem/1.4 ui-monospace, monospace; }

.confirm-actions {
  margin: 0.125rem 0 0;
}

.confirm-actions .btn:not(.btn-primary):enabled {
  background: var(--color-base-200);
  color: var(--text);
}
</style>
