<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/list.css'
import 'daisyui/components/status.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataStatus } from '@/desktop/metadata'

const props = defineProps<{
  progress?: MetadataStatus['planProgress']
  pending: boolean
  canCancel: boolean
  canRestart: boolean
  label: (group: string, value: string) => string
  formatDate: (time: number) => string
}>()
const emit = defineEmits<{ cancel: [], restart: [] }>()
const t = useUiText()
const scopeLabel = computed(() => t(`dataRecovery.planProgress.scope.${props.progress?.scope ?? 'items'}`))
const phase = computed(() => props.progress?.phase ?? 'unknown')
const settledPartial = computed(() => phase.value === 'settled' && props.progress?.items.some(item => item.privateFieldsUnverified))
const settledComplete = computed(() => phase.value === 'settled' && !settledPartial.value)
</script>

<template>
  <section id="metadata-plan-progress" class="alert alert-soft alert-vertical plan-progress"
    :class="settledComplete ? 'alert-success' : 'alert-warning'" :aria-label="scopeLabel"
    :data-phase="phase" :data-scope="progress?.scope">
    <div class="plan-header">
      <div class="plan-summary" role="status">
        <span class="status" :class="settledComplete ? 'status-success' : 'status-warning'" aria-hidden="true" />
        <div>
          <strong>{{ scopeLabel }}</strong>
          <p>{{ t(`dataRecovery.planProgress.phase.${settledPartial ? 'settledPartial' : phase}`) }}</p>
          <p v-if="pending && progress?.blocker">
            {{ t('dataRecovery.planProgress.lastBlocker', { reason: t(progress.blocker) }) }}
          </p>
          <p v-if="phase === 'settled' && progress?.settledAt != null">
            {{ t('dataRecovery.planProgress.settledAt', { time: formatDate(progress.settledAt) }) }}
          </p>
        </div>
      </div>
      <div v-if="pending" class="plan-actions">
        <button id="metadata-cancel" type="button" class="btn btn-sm" :disabled="!canCancel" @click="emit('cancel')">
          <AppIcon name="close" />{{ t('dataRecovery.cancelPlan') }}
        </button>
        <button id="metadata-restart" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
          :disabled="!canRestart" @click="emit('restart')">
          <AppIcon name="refresh" />{{ t('dataRecovery.restart') }}
        </button>
      </div>
    </div>
    <template v-if="progress?.items.length">
      <p id="metadata-plan-readback-note">{{ t('dataRecovery.planProgress.itemHelp') }}</p>
      <ul class="list plan-items" aria-describedby="metadata-plan-readback-note">
        <li v-for="item in progress.items" :key="`${item.kind}:${item.key}`" class="list-row"
          :data-kind="item.kind" :data-key="item.key" :data-verified="String(item.verified)">
          <span class="list-col-grow">{{ label('kind', item.kind) }}: <code><bdi>{{ item.key }}</bdi></code></span>
          <span class="badge badge-sm badge-soft h-auto whitespace-normal text-start" :class="item.verified && !item.privateFieldsUnverified ? 'badge-info' : 'badge-warning'">
            {{ t(`dataRecovery.planProgress.${!item.verified ? 'unverified' : item.privateFieldsUnverified ? 'verifiedPublicOnly' : 'verified'}`) }}
          </span>
        </li>
      </ul>
    </template>
  </section>
</template>

<style scoped>
.plan-progress {
  grid-template-columns: minmax(0, 1fr);
  justify-content: stretch;
  justify-items: stretch;
  text-align: start;
}

.plan-header,
.plan-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.plan-summary {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  min-inline-size: 0;
  flex: 1 1 18rem;
}

.plan-actions {
  margin-inline-start: auto;
}

.plan-actions .btn:not(.btn-primary):enabled {
  background: var(--appearance-card);
  color: var(--text);
}

.plan-actions svg {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

.plan-items .list-row {
  align-items: start;
  padding: 0.5rem 0;
  overflow-wrap: anywhere;
}
</style>
