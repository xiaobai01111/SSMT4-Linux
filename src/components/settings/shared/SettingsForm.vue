<script setup lang="ts">
defineProps<{ title: string, subtitle?: string }>()
</script>

<template>
  <div class="settings-form">
    <header>
      <div>
        <h2 id="settings-page-heading">{{ title }}</h2>
        <p v-if="subtitle" class="settings-subtitle">{{ subtitle }}</p>
      </div>
      <slot name="action" />
    </header>
    <slot />
  </div>
</template>

<style scoped>
.settings-form {
  --appearance-card: light-dark(#fff, #1a1c1e);
  --appearance-border: light-dark(#d6d9de, #303235);
  --appearance-muted: light-dark(#575d67, #aaadb4);
  --appearance-accent: light-dark(#0864ac, #459fff);
  --slider-blue: light-dark(#0875c9, #409cff);
  --group-inset: clamp(0.75rem, 1.5vw, 1.375rem);
  container-type: inline-size;
  display: flex;
  flex-direction: column;
  gap: clamp(1rem, 1.65vw, 1.625rem);
  min-block-size: 100%;
  padding: clamp(0.875rem, 2vw, 2rem);
  border: 1px solid light-dark(#dfe2e8, #25272b);
  border-radius: 0.875rem;
  background: light-dark(#f6f7f9, #14171a);
}

header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 1rem;
  padding-block-end: 0.75rem;
  border-block-end: 1px solid var(--appearance-border);
}

h2 {
  margin: 0;
  font-size: clamp(1.25rem, 1.6vw, 1.5rem);
  line-height: 1.35;
}

.settings-subtitle {
  margin: 0.25rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.9375rem;
}
</style>
