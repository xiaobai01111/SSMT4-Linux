<script setup lang="ts">
defineProps<{ rows: { label: string, text: string }[], warnings: string[], saving: boolean, error: string, canFinish: boolean }>()
const t = useUiText()
</script>

<template>
  <div class="document-step setup-form">
    <header>
      <h1 id="ready-heading">{{ t('onboarding.ready.title') }}</h1>
      <p>{{ t('onboarding.ready.intro') }}</p>
    </header>
    <h2 id="setup-report" class="setup-label">{{ t('onboarding.ready.report') }}</h2>
    <dl class="report" aria-labelledby="setup-report">
      <div v-for="row in rows" :key="row.label">
        <dt>{{ t(row.label) }}</dt>
        <dd><bdi>{{ row.text }}</bdi></dd>
      </div>
    </dl>
    <aside class="alert document-note" aria-labelledby="setup-result">
      <div>
        <strong id="setup-result">{{ t(warnings.length ? 'onboarding.ready.attention' : 'onboarding.ready.noWarnings') }}</strong>
        <ul v-if="warnings.length"><li v-for="warning in warnings" :key="warning">{{ warning }}</li></ul>
        <p v-else>{{ t('onboarding.ready.noWarningsHelp') }}</p>
      </div>
    </aside>
    <p v-if="!canFinish" class="setup-message">{{ t('onboarding.ready.desktopOnly') }}</p>
    <p v-if="saving || error" class="setup-message" role="status">{{ saving ? t('onboarding.ready.saving') : t(error) }}</p>
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped src="./setup-form.css"></style>
<style scoped>
/* 宿主路径和硬件结果不要撑大弹窗；窄窗仍保留清楚的键值层次。 */
.report { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 15rem), 1fr)); gap: 1px; border: 1px solid var(--surface-border); background: var(--surface-border); overflow: hidden; border-radius: var(--radius-box); }
.report div { padding: 0.75rem 1rem; background: var(--surface); overflow-wrap: anywhere; }
.report > :last-child:nth-child(odd) { grid-column: 1 / -1; }
.report dt { margin-block-end: 0.25rem; font-size: 0.875rem; color: var(--muted); }
.report dd { margin: 0; font-weight: 550; }
.document-note { display: block; }
.document-note ul { margin: 0.375rem 0 0; padding-inline-start: 1.25rem; color: var(--muted); }
</style>
