<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/table.css'
import { ElButton } from 'element-plus/es/components/button/index'
import { ElCheckbox } from 'element-plus/es/components/checkbox/index'
import 'element-plus/es/components/button/style/css'
import 'element-plus/es/components/checkbox/style/css'
import AppIcon from '@/components/icons/AppIcon.vue'
import projectLicense from '../../../LICENSE?raw'
import OnboardingDocument from './OnboardingDocument.vue'

const termsAccepted = defineModel<boolean>('termsAccepted', { required: true })
const privacyRead = defineModel<boolean>('privacyRead', { required: true })
const t = useUiText()
const documents = ['terms', 'privacy', 'licenses', 'services'] as const
const activeDocument = ref<typeof documents[number]>()
</script>

<template>
  <div class="document-step">
    <header>
      <h1 id="agreements-heading">{{ t('onboarding.steps.privacy') }}</h1>
      <p>{{ t('onboarding.agreements.intro') }}</p>
    </header>

    <div class="document-table">
      <table class="table" :aria-label="t('onboarding.steps.privacy')">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.agreements.columns.document') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.summary') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.version') }}</th>
            <th scope="col">{{ t('onboarding.agreements.columns.action') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="key in documents" :key="key">
            <th :id="`document-${key}`" scope="row">{{ t(`onboarding.agreements.${key}.title`) }}</th>
            <td>{{ t(`onboarding.agreements.${key}.summary`) }}</td>
            <!-- 这里是引导文档版本，所附许可证原文保留自己的版本。 -->
            <td>1.0.0</td>
            <td>
              <ElButton link type="primary" :aria-describedby="`document-${key}`" @click="activeDocument = key">
                {{ t('onboarding.agreements.read') }}
              </ElButton>
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <fieldset class="confirmations">
      <legend>{{ t('onboarding.agreements.confirm.title') }}</legend>
      <ElCheckbox v-model="termsAccepted">{{ t('onboarding.agreements.confirm.terms') }}</ElCheckbox>
      <ElCheckbox v-model="privacyRead">{{ t('onboarding.agreements.confirm.privacy') }}</ElCheckbox>
    </fieldset>

    <aside class="alert document-note" aria-labelledby="privacy-note-title">
      <AppIcon name="shield" />
      <div>
        <strong id="privacy-note-title">{{ t('onboarding.agreements.notice.title') }}</strong>
        <p>{{ t('onboarding.agreements.notice.body') }}</p>
      </div>
    </aside>

    <OnboardingDocument v-if="activeDocument" :document="activeDocument" :title="t(`onboarding.agreements.${activeDocument}.title`)"
      @closed="activeDocument = undefined">
      <template v-if="activeDocument === 'licenses'">
        <h2 class="license-heading">{{ t('onboarding.agreements.licenses.fullText') }}</h2>
        <pre lang="zh-CN" class="license-text">{{ projectLicense }}</pre>
      </template>
    </OnboardingDocument>
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped>
.license-heading { font-size: 1rem; margin: 1.25rem 0 0.5rem; }
.license-text { margin: 0; color: var(--muted); white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
