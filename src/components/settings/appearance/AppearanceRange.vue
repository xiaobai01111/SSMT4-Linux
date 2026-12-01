<script setup lang="ts">
import AppearanceRow from '@/components/settings/shared/AppearanceRow.vue'
import { appearanceRanges, type RangeKey } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'

const props = defineProps<{ setting: RangeKey, label: string, description: string, unit: '%' | 'px' }>()
const preferences = usePreferencesStore()
const limits = computed(() => appearanceRanges[props.setting])
const value = computed(() => preferences.appearance[props.setting])
const readout = computed(() => `${value.value}${props.unit === '%' ? '%' : ' px'}`)
const progress = computed(() => 100 * (value.value - limits.value.min) / (limits.value.max - limits.value.min) + '%')

function preview(event: Event) {
  preferences.drafts[props.setting] = (event.target as HTMLInputElement).valueAsNumber
}
function clearPreview() {
  delete preferences.drafts[props.setting]
}
function save(event: Event) {
  void preferences.update([props.setting, (event.target as HTMLInputElement).valueAsNumber])
  clearPreview()
}
// 离开子页或系统取消拖动时，丢弃尚未提交的预览。
onBeforeUnmount(clearPreview)
</script>

<template>
  <AppearanceRow :control="setting" :label="label" :description="description">
    <input
      :id="setting" type="range" :min="limits.min" :max="limits.max" :value="value"
      :style="{ '--progress': progress }" :aria-valuetext="readout" :aria-describedby="setting + '-hint'"
      @input="preview" @change="save" @pointercancel="clearPreview"
    />
    <output :for="setting" aria-live="off">{{ readout }}</output>
  </AppearanceRow>
</template>

<style scoped>
input {
  flex: 1;
  min-inline-size: 0;
  inline-size: 100%;
  block-size: 1.75rem;
  margin: 0;
  appearance: none;
  background: transparent;
  cursor: pointer;
  --track: light-dark(#c5c9cf, #454647);
  --fill: linear-gradient(to right, var(--slider-blue) var(--progress), var(--track) var(--progress));
}

input::-webkit-slider-runnable-track {
  block-size: 0.375rem;
  border-radius: 1rem;
  background: var(--fill);
}

input::-moz-range-track {
  block-size: 0.375rem;
  border-radius: 1rem;
  background: var(--fill);
}

input::-webkit-slider-thumb {
  inline-size: 1.25rem;
  block-size: 1.25rem;
  margin-block-start: -0.4375rem;
  appearance: none;
  border: 2px solid var(--slider-blue);
  border-radius: 50%;
  background: white;
}

input::-moz-range-thumb {
  box-sizing: border-box;
  inline-size: 1.25rem;
  block-size: 1.25rem;
  border: 2px solid var(--slider-blue);
  border-radius: 50%;
  background: white;
}

input:focus-visible {
  outline: 2px solid var(--appearance-accent);
  outline-offset: 2px;
}

output {
  flex: none;
  min-inline-size: 5.5ch;
  margin-inline-start: clamp(0.5rem, 2.5cqi, 2.5rem);
  color: var(--appearance-muted);
  font: 0.8125rem/1.5 ui-monospace, monospace;
  text-align: end;
}
</style>
