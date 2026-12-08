<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'
import type { BrowserCheckReceipt } from '../recoveryGroups'

defineProps<{
  groups?: Map<string, Set<string>>
  results: Map<string, BrowserCheckReceipt>
  latest?: string
  retryable: Set<string>
  disabled: boolean
  label: (group: string, value: string) => string
}>()
const emit = defineEmits<{ check: [digest: string] }>()
const t = useUiText()
</script>

<template>
  <section aria-labelledby="metadata-browser-source-heading" class="space-y-3">
    <h3 id="metadata-browser-source-heading" class="font-semibold">{{ t('dataRecovery.browserSource.title') }}</h3>
    <p v-if="groups?.size">{{ t('dataRecovery.browserSource.scope') }}</p>
    <div v-for="[digest, receipt] in results" :id="digest === latest ? 'metadata-browser-source-result' : undefined" :key="digest"
      :data-browser-source-result="digest" :data-outcome="receipt.outcome" class="alert alert-soft"
      :class="receipt.outcome === 'checked' ? 'alert-info' : 'alert-warning'">
      <div role="status">
        <strong :id="`metadata-browser-source-checked-${digest}`">
          {{ t(digest === latest ? 'dataRecovery.browserSource.latest' : 'dataRecovery.browserSource.result', { id: digest.slice(0, 8) }) }}
        </strong>
        <p>{{ t(`dataRecovery.browserSource.${receipt.outcome}`) }}</p>
        <p v-if="receipt.counts">{{ t('dataRecovery.browserOffline.counts', receipt.counts) }}</p>
      </div>
      <button v-if="retryable.has(digest) && !groups?.has(digest)" :data-browser-source-check="digest" type="button" class="btn btn-sm"
        :aria-describedby="`metadata-browser-source-checked-${digest}`" :disabled="disabled" @click="emit('check', digest)">
        {{ t('dataRecovery.browserSource.retry') }}
      </button>
    </div>
    <ul v-if="groups?.size" class="space-y-2">
      <li v-for="[digest, kinds] in groups" :key="digest" :data-browser-source-group="digest" class="alert alert-soft alert-info">
        <div :id="`metadata-browser-source-group-${digest}`">
          <strong>{{ t('dataRecovery.browserSource.source', { id: digest.slice(0, 8) }) }}</strong>
          <p>{{ t('dataRecovery.browserSource.covers', { items: Array.from(kinds, kind => label('kind', kind)).join(' · ') }) }}</p>
        </div>
        <button :data-browser-source-check="digest" type="button" class="btn btn-sm"
          :aria-describedby="`metadata-browser-source-group-${digest}`" :disabled="disabled" @click="emit('check', digest)">
          {{ t(retryable.has(digest) ? 'dataRecovery.browserSource.retry' : 'dataRecovery.browserSource.action') }}
        </button>
      </li>
    </ul>
  </section>
</template>
