<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/list.css'
import { ElButton } from 'element-plus/es/components/button/index'
import 'element-plus/es/components/button/style/css'
import AppIcon from '@/components/icons/AppIcon.vue'
import OnboardingDocument from './OnboardingDocument.vue'

const t = useUiText()
const showDocument = ref(false)
const issues = ['launcher', 'linux', 'games', 'mods', 'downloads', 'data'] as const
</script>

<template>
  <div class="document-step">
    <header>
      <h1 id="alpha-heading">{{ t('onboarding.steps.alpha') }}</h1>
      <p>{{ t('onboarding.alpha.intro') }}</p>
    </header>

    <aside class="alert document-note" aria-labelledby="alpha-risk">
      <AppIcon name="shield" />
      <div>
        <strong id="alpha-risk">{{ t('onboarding.alpha.riskTitle') }}</strong>
        <p>{{ t('onboarding.alpha.riskBody') }}</p>
        <ElButton link type="primary" aria-haspopup="dialog" @click="showDocument = true">
          {{ t('onboarding.alpha.document.read') }}
        </ElButton>
      </div>
    </aside>

    <section aria-labelledby="alpha-issues">
      <h2 id="alpha-issues">{{ t('onboarding.alpha.issues.title') }}</h2>
      <ul class="list" role="list">
        <li v-for="issue in issues" :key="issue" class="list-row">
          <div class="list-col-grow">
            <strong>{{ t(`onboarding.alpha.issues.${issue}.title`) }}</strong>
            <p>{{ t(`onboarding.alpha.issues.${issue}.summary`) }}</p>
          </div>
        </li>
      </ul>
    </section>

    <p class="alpha-feedback">{{ t('onboarding.alpha.feedback') }}</p>
    <OnboardingDocument v-if="showDocument" document="alpha" :title="t('onboarding.alpha.document.title')"
      @closed="showDocument = false" />
  </div>
</template>

<style scoped src="./document-step.css"></style>

<style scoped>
h2 { margin: 1.5rem 0 0; font-size: 1rem; }
.document-note .el-button { margin-block-start: 0.5rem; }
.list-row { padding: 0.75rem 0; }
.list-row p { margin: 0.25rem 0 0; color: var(--muted); }
.alpha-feedback { margin: 1rem 0 0; color: var(--muted); }
</style>
