<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'

// 布局只改变展示方式，不会重建库或清除搜索和已选条目。
const layout = defineModel<'grid' | 'list'>({ required: true })
const t = useUiText()
</script>

<template>
  <div class="layouts">
    <button v-for="item in ['grid', 'list'] as const" :key="item" type="button" :aria-pressed="layout === item"
      :aria-label="t('mods.workspace.' + item)" :title="t('mods.workspace.' + item)" @click="layout = item">
      <AppIcon :name="item" />
    </button>
  </div>
</template>

<style scoped>
.layouts {
  display: flex;
  border-radius: var(--radius-field);
  border: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  padding: .15rem;
}
button {
  display: grid;
  place-items: center;
  color: var(--appearance-muted);
  cursor: pointer;
  border: none;
  border-radius: .35rem;
  width: 1.95rem;
  height: 1.85rem;
  background: none;
}
button:hover { background: var(--hover); }
button[aria-pressed=true] { background: var(--mod-selection); color: var(--appearance-accent); }
svg { width: 1rem; height: 1rem; }
</style>
