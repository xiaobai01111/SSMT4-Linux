<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import type { GamePathKind } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'

const props = withDefaults(defineProps<{
  label: string, kind?: GamePathKind, placeholder?: string, defaultPath?: string, defaultLabel?: string,
  showPicker?: boolean, invalid?: boolean, describedBy?: string, readonly?: boolean,
}>(), { kind: 'file', showPicker: true })
const path = defineModel<string>({ required: true })
// 默认路径只用于显示。清空后可继续输入，离开输入框才重新显示继承的路径。
const cleared = ref(false)
const shownPath = computed({
  get: () => (props.readonly ? props.defaultPath : path.value || (!cleared.value && props.defaultPath)) || '',
  set: (value: string) => { cleared.value = !value; path.value = value },
})
const id = useId()
const t = useUiText()
// 浏览器没有绝对路径选择权限，输入框仍可直接编辑现有值。
const choose = window.ssmt4Desktop?.chooseGamePath
const busy = ref(false)

async function browse() {
  if (!choose || busy.value) return
  busy.value = true
  try {
    const reply = await choose(props.kind)
    // 取消与故障都保留原值，不用空字符串覆盖用户输入。
    if (reply.status === 'selected') path.value = reply.path
    else if (reply.status === 'canceled') showNotification('info', props.label, t('game.path.selectionCanceled'))
    else throw reply
  } catch (cause) {
    // 传输异常与宿主返回的故障采用相同提示，不回显底层错误。
    showNotification('error', props.label, t(handledFailure('game_path', cause, 'game.path.selectionFailed')))
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="editor-field">
    <label :id="id + '-label'" :for="id">{{ label }}<small v-if="defaultLabel && defaultPath && (readonly || (!path && !cleared))"> · {{ defaultLabel }}</small></label>
    <div class="path-controls">
      <input :id="id" v-model="shownPath" class="input input-sm technical" type="text" dir="ltr" @blur="cleared = false"
        :placeholder="placeholder || (!choose ? t('game.path.browserManualEntry') : '')"
        :aria-invalid="invalid || undefined" :aria-describedby="describedBy" :readonly="readonly" />
      <button v-if="choose && showPicker && !readonly" :id="id + '-browse'" class="btn btn-sm" type="button" :disabled="busy"
        :aria-labelledby="id + '-browse ' + id + '-label'" @click="browse">{{ t('game.path.browse') }}</button>
    </div>
  </div>
</template>

<style scoped>
.path-controls { display: flex; align-items: center; gap: 0.375rem; min-width: 0; }
.path-controls input { flex: 1; min-width: 0; }
</style>
