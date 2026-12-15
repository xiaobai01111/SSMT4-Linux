<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'

// 检测报告只读。配置窗口负责切换到草稿，仍由用户显式保存。
defineProps<{ conflict: { registered: string, custom: string, unresolved?: boolean, native?: boolean }, report?: boolean }>()
defineEmits<{ restore: [] }>()
const t = useUiText()
</script>

<template>
  <div class="entry-conflict" :class="{ 'alert alert-soft alert-warning alert-vertical': !report }" role="status">
    <strong>{{ t(conflict.unresolved ? 'game.import.entryUnresolved' : 'game.import.entryConflict') }}</strong>
    <dl>
      <dt>{{ t('game.import.customEntry') }}</dt>
      <dd><bdi class="technical" dir="ltr">{{ conflict.custom }}</bdi></dd>
      <dt>{{ t('game.import.registeredEntry') }}</dt>
      <dd><bdi class="technical" dir="ltr">{{ conflict.registered }}</bdi></dd>
    </dl>
    <span v-if="report">{{ t('game.import.entryCheckHint') }}</span>
    <template v-else>
      <span>{{ t(conflict.native ? 'game.import.entryNativeHint' : 'game.import.entryConflictHint') }}</span>
      <button type="button" class="btn btn-sm" @click="$emit('restore')">{{ t('game.import.useAutoEntry') }}</button>
    </template>
  </div>
</template>

<style scoped>
/* 真实路径可能包含多个长目录名。窄窗口和检测列表都允许换行及复制。 */
.entry-conflict { display: grid; grid-template-columns: minmax(0, 1fr); gap: 0.5rem; min-width: 0; text-align: start; }
.entry-conflict.alert { justify-items: stretch; color: var(--book-ink); }
.alert strong { color: var(--book-mark); }
.alert dt { color: var(--book-muted); }
dl { display: grid; gap: 0.25rem 0.65rem; grid-template-columns: minmax(0, max-content) minmax(0, 1fr); margin: 0; }
dd { margin: 0; overflow-wrap: anywhere; user-select: text; }
.btn { justify-self: start; }
@container (max-width: 30rem) { dl { grid-template-columns: minmax(0, 1fr); } }
</style>
