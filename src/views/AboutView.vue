<script setup lang="ts">
import IconDocumentation from '@/components/icons/IconDocumentation.vue'

const t = useUiText()
useHead(() => ({ title: t('about.title') }))
</script>

<template>
  <section>
    <h1>{{ t('about.heading') }}</h1>
    <p>{{ t('about.technology') }}</p>
    <a href="https://nuxt.com/docs/4.x/getting-started/introduction">
      <IconDocumentation aria-hidden="true" />
      {{ t('about.nuxtDocs') }}
    </a>
  </section>
</template>

<style scoped>
section {
  inline-size: min(100%, 50rem);
  margin-inline: auto;
  padding: 2rem 1.5rem;
}

a {
  color: var(--focus);
}
</style>
