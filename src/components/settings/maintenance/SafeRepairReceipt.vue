<script setup lang="ts">
import 'daisyui/components/alert.css'
import type { MetadataSafeRepairResult } from '@/desktop/metadata'

defineProps<{ result: MetadataSafeRepairResult }>()
const t = useUiText()
</script>

<template>
  <div id="metadata-safe-repair-result" class="alert alert-soft" role="status"
    :class="result.outcome === 'repaired' && !result.unverifiedHeadResults ? 'alert-success'
      : result.outcome === 'noChange' && !result.unverifiedHeadResults ? 'alert-info' : 'alert-warning'">
    <div>
      <p><strong>{{ t(`dataRecovery.safeRepair.${result.outcome}`) }}</strong></p>
      <template v-if="result.outcome === 'repaired' || result.outcome === 'noChange'">
        <p v-if="result.reportRebuilt">{{ t('dataRecovery.safeRepair.reportRebuilt') }}</p>
        <p v-if="result.headResults">{{ t('dataRecovery.safeRepair.headResults', { n: result.headResults }) }}</p>
        <p v-if="result.unverifiedHeadResults">{{ t('dataRecovery.safeRepair.unverified', { n: result.unverifiedHeadResults }) }}</p>
        <p>{{ t('dataRecovery.safeRepair.remaining') }}</p>
      </template>
    </div>
  </div>
</template>
