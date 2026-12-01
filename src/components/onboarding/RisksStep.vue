<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/table.css'
import { ElButton } from 'element-plus/es/components/button/index'
import { ElCheckbox } from 'element-plus/es/components/checkbox/index'
import 'element-plus/es/components/button/style/css'
import 'element-plus/es/components/checkbox/style/css'
import AppIcon from '@/components/icons/AppIcon.vue'
import OnboardingDocument from './OnboardingDocument.vue'

// 和协议确认一样，只在本次向导中保留，不写入宿主状态。
const acknowledged = defineModel<boolean>({ required: true })
const showDocument = ref(false)
const t = useUiText()
const categories = ['compatibility', 'files', 'sources', 'system'] as const
</script>

<template>
  <div class="document-step">
    <header>
      <h1 id="risks-heading">{{ t('onboarding.steps.risks') }}</h1>
      <p>{{ t('onboarding.risks.intro') }}</p>
    </header>

    <div class="risk-table">
      <table class="table" :aria-label="t('onboarding.risks.overview')">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.risks.category') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.summary') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="category in categories" :key="category">
            <th scope="row">{{ t(`onboarding.risks.${category}.title`) }}</th>
            <td>{{ t(`onboarding.risks.${category}.summary`) }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <h2 id="risk-document-list">{{ t('onboarding.risks.fullNotice') }}</h2>
    <div class="document-table">
      <table class="table" aria-labelledby="risk-document-list">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.agreements.columns.document') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.summary') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.version') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.action') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <th id="risk-document-title" scope="row">{{ t('onboarding.risks.document.title') }}</th>
            <td>{{ t('onboarding.risks.document.summary') }}</td>
            <td>1.0.0</td>
            <td>
              <ElButton link type="primary" aria-describedby="risk-document-title" @click="showDocument = true">
                {{ t('onboarding.agreements.read') }}
              </ElButton>
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <!-- 阅读确认不是对后续文件或系统操作的授权。 -->
    <aside class="alert document-note risk-note" aria-labelledby="risk-note-title">
      <AppIcon name="shield" />
      <div>
        <strong id="risk-note-title">{{ t('onboarding.risks.notice.title') }}</strong>
        <p>{{ t('onboarding.risks.notice.body') }}</p>
      </div>
    </aside>

    <fieldset class="confirmations" aria-describedby="risk-confirm-help">
      <legend>{{ t('onboarding.risks.confirm.title') }}</legend>
      <ElCheckbox v-model="acknowledged">{{ t('onboarding.risks.confirm.label') }}</ElCheckbox>
      <p id="risk-confirm-help">{{ t('onboarding.risks.confirm.help') }}</p>
    </fieldset>

    <OnboardingDocument v-if="showDocument" document="risks" :title="t('onboarding.risks.document.title')"
      @closed="showDocument = false" />
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped>
/* 告警沿用应用的语义色，不影响长文弹窗和上一步。 */
.risk-table { border: 1px solid var(--surface-border); border-radius: var(--radius-box); overflow: hidden; }
h2 { margin: 1.5rem 0 0.75rem; font-size: 1rem; }
.risk-note { margin-block-start: 1.25rem; }
.risk-note svg { color: var(--color-warning); }
.confirmations { margin-block-end: 0; }
.confirmations p { margin: 0 0 0 1.375rem; color: var(--muted); }
</style>
