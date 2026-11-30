<script setup lang="ts">
import 'daisyui/components/collapse.css'
defineProps<{ title: string, open?: boolean, group?: string }>()
</script>

<template>
  <details class="collapse collapse-arrow editor-section" :open="open" :name="group">
    <summary class="collapse-title">{{ title }}</summary>
    <div class="collapse-content"><slot /></div>
  </details>
</template>

<style scoped>
.editor-section { display: block; overflow: visible; border-radius: 0; border-top: 1px solid var(--book-rule); }
.editor-section > summary { display: block; min-height: 0; padding: .9rem 2rem .9rem 0; cursor: pointer; font-size: .97rem; font-weight: 650; }
.editor-section > summary::after { color: var(--book-mark); right: .4rem; }
.editor-section[open] > .collapse-content { padding: .15rem 0 1.25rem; }
</style>
