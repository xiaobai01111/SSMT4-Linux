<script setup lang="ts">
import GamePathInput from '@/components/games/GamePathInput.vue'
import GameRuntimeVersion from '@/components/games/profile/GameRuntimeVersion.vue'
import { declaredRuntimeMode, runtimeModes, type GameRuntime } from '@/features/games/runtime'
import { matchesRuntime, runtimeValue, setRuntimeValue, type RuntimeField } from '@/features/games/runtimeForm'

const props = defineProps<{ runtime: GameRuntime, field: RuntimeField }>()
const t = useUiText()
const value = computed({
  get: () => runtimeValue(props.runtime, props.field.path),
  set: next => setRuntimeValue(props.runtime, props.field.path, next),
})
const source = computed(() => props.field.control === 'version'
  ? (props.field.runtimeComponent ? declaredRuntimeMode(props.runtime.mode)?.component : props.field.source)
  : undefined)
const choices = computed(() => props.field.control === 'runtimeMode' ? runtimeModes
  : props.field.control === 'select' ? props.field.options : [])
const label = computed(() => t(props.field.label))
const disabled = computed(() => !matchesRuntime(props.runtime, props.field.enableWhen))
const wide = computed(() => props.field.wide === true || (!!props.field.wide && matchesRuntime(props.runtime, props.field.wide)))
const style = computed(() => ({ 'editor-wide': wide.value }))

// 数字框清空时 valueAsNumber 为 NaN，不能将无效数值写入配置或导出文件。
function readNumber(event: Event) {
  if (props.field.control !== 'number') return
  const number = (event.currentTarget as HTMLInputElement).valueAsNumber
  value.value = Number.isFinite(number) ? Math.max(props.field.min, number) : props.field.min
}

function changeCheck(event: Event) {
  if (props.field.control === 'version' && props.field.check) {
    setRuntimeValue(props.runtime, props.field.check.path, (event.currentTarget as HTMLInputElement).checked)
  }
}
</script>

<template>
  <GameRuntimeVersion v-if="field.control === 'version' && source" :key="source" :model-value="String(value)" :kind="source"
    :label="label" :class="style" :disabled="disabled" @update:model-value="value = $event">
    <label v-if="!disabled && field.check && matchesRuntime(runtime, field.check.when)" class="editor-check">
      <input type="checkbox" class="checkbox checkbox-sm" :checked="runtimeValue(runtime, field.check.path) === true"
        @change="changeCheck" />{{ t(field.check.label) }}
    </label>
  </GameRuntimeVersion>
  <GamePathInput v-else-if="field.control === 'file' || field.control === 'directory'" :model-value="String(value)"
    :label="label" :kind="field.control" :class="style" :readonly="disabled"
    :placeholder="field.placeholder && t(field.placeholder)" @update:model-value="value = $event" />
  <label v-else-if="field.control === 'check'" class="editor-check" :class="style">
    <input v-model="value" type="checkbox" class="checkbox checkbox-sm" :disabled="disabled" />{{ label }}
  </label>
  <label v-else class="editor-field" :class="style">{{ label }}
    <select v-if="field.control === 'select' || field.control === 'runtimeMode'" v-model="value" class="select select-sm" :disabled="disabled">
      <!-- 资源更新移除选项时，保留旧值，避免编辑其他字段时悄悄覆盖偏好。 -->
      <option v-if="!choices.some(item => item.value === value)" :value="value" disabled>{{ t('game.runtime.legacyCustom') }}</option>
      <option v-for="item in choices" :key="item.value" :value="item.value">{{ t(item.label, item.params) }}</option>
    </select>
    <input v-else-if="field.control === 'number'" :value="value" type="number" :min="field.min" :step="field.step"
      class="input input-sm technical" :disabled="disabled" @input="readNumber" />
    <input v-else-if="field.control === 'text'" v-model="value" class="input input-sm technical" dir="ltr"
      :disabled="disabled" :inputmode="field.numeric ? 'numeric' : undefined" :placeholder="field.placeholder && t(field.placeholder)" />
  </label>
</template>
