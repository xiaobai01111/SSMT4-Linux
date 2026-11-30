<script setup lang="ts">
defineProps<{ title: string }>()
const heading = useId()
</script>

<template>
  <section class="appearance-group" :aria-labelledby="heading">
    <h3 :id="heading">{{ title }}</h3>
    <div class="appearance-group__body"><slot /></div>
  </section>
</template>

<style scoped>
.appearance-group {
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

h3 {
  margin: 0;
  padding: 1.125rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  line-height: 1.4;
}

.appearance-group__body {
  display: grid;
  gap: 0.25rem;
  padding: 0.375rem var(--group-inset);
}
</style>
