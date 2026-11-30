<script setup lang="ts">
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'

defineProps<{ control: string, label: string, description?: string, checked: boolean, disabled?: boolean }>()
const emit = defineEmits<{ change: [enabled: boolean] }>()
</script>

<template>
  <AppearanceRow :control="control" :label="label" :description="description">
    <input
      :id="control" type="checkbox" role="switch" class="appearance-switch"
      :aria-describedby="description ? control + '-hint' : undefined" :disabled="disabled" :checked="checked"
      @change="emit('change', ($event.target as HTMLInputElement).checked)"
    />
  </AppearanceRow>
</template>

<style scoped>
.appearance-switch {
  display: flex;
  align-items: center;
  flex: none;
  inline-size: 2.5rem;
  block-size: 1.375rem;
  margin: 0;
  padding: 2px;
  appearance: none;
  border: 1px solid var(--appearance-muted);
  border-radius: 2rem;
  background: light-dark(#e2e4e8, #35383d);
  cursor: pointer;
}

.appearance-switch::before {
  inline-size: 1rem;
  block-size: 1rem;
  border-radius: 50%;
  background: var(--appearance-muted);
  content: '';
}

.appearance-switch:checked {
  justify-content: flex-end;
  border-color: transparent;
  background: light-dark(#303540, #e5e9f1);
}

.appearance-switch:checked::before {
  background: light-dark(#fff, #14171a);
}

.appearance-switch:disabled {
  opacity: 0.34;
  cursor: default;
}

.appearance-switch:focus-visible {
  outline: 2px solid var(--appearance-accent);
  outline-offset: 3px;
}
</style>
