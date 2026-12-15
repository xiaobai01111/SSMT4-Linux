<script setup lang="ts">
import type { LocalModFilter } from '@/features/mods/model'

const props = defineProps<{ entries: ReadonlyArray<{ enabled: boolean }>, blocked?: boolean }>()
const filter = defineModel<LocalModFilter>({ required: true })
const t = useUiText()
// 搜索和角色筛选先于状态筛选，计数反映切换到对应状态后会看到的内容。
const counts = computed(() => {
  const enabled = props.entries.filter(item => item.enabled).length
  return { all: props.entries.length, enabled, disabled: props.entries.length - enabled }
})
</script>

<template>
  <div class="segmented-group" role="group" :aria-label="t('mods.local.filterLabel')">
    <button v-for="option in ['all', 'enabled', 'disabled'] as const" :key="option" type="button"
      class="segmented-option" :aria-pressed="filter === option" :aria-label="t('mods.local.filter.' + option)" @click="filter = option">
      {{ t('mods.local.filter.' + option) }}<small v-if="!blocked">{{ counts[option] }}</small>
    </button>
  </div>
</template>

<style scoped>
.segmented-group { display: flex; flex-wrap: wrap; margin-inline-end: auto; gap: .25rem; }
.segmented-option {
  display: flex;
  align-items: center;
  gap: .4rem;
  color: var(--appearance-muted);
  border: 0;
  background: transparent;
  padding: .55rem .8rem;
  border-radius: var(--radius-field);
  font-size: .84rem;
  cursor: pointer;
}
.segmented-option:hover { background: var(--hover); }
.segmented-option[aria-pressed=true] { color: var(--appearance-accent); background: var(--mod-selection); font-weight: 600; }
small { font-size: .75rem; font-variant-numeric: tabular-nums; }
@container (max-width: 28rem) {
  .segmented-option { padding-inline: .5rem; }
}
</style>
