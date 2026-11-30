<script setup lang="ts">
defineProps<{ control: string, label: string, description?: string }>()
</script>

<template>
  <div class="appearance-row">
    <div>
      <label :for="control">{{ label }}</label>
      <p v-if="description" :id="control + '-hint'">{{ description }}</p>
    </div>
    <div class="appearance-row__control"><slot /></div>
  </div>
</template>

<style scoped>
.appearance-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(12rem, 32%);
  align-items: center;
  gap: 0.625rem 1.5rem;
  padding-block: 0.875rem;
  overflow-wrap: anywhere;
}

label {
  font-size: 1rem;
  font-weight: 500;
}

p {
  margin: 0.125rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

.appearance-row__control {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  min-inline-size: 0;
}

@container (max-width: 32rem) {
  .appearance-row {
    grid-template-columns: minmax(0, 1fr);
  }

  .appearance-row:has([role="switch"]) {
    grid-template-columns: minmax(0, 1fr) auto;
    column-gap: 0.625rem;
  }
}
</style>
