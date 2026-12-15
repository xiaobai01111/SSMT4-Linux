<script setup lang="ts">
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'

defineProps<{
  title: string
  confirm?: string
  editing?: boolean
  icon?: InstanceType<typeof AppIcon>['$props']['name']
  context?: string
}>()
const emit = defineEmits<{ confirm: [] }>()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')

// 保留内部表单和版本选择。原生模态框负责焦点约束、Esc 返回与背景不可操作。
function close() {
  dialog.value?.close()
}

defineExpose({ open: () => dialog.value?.showModal(), close })
onBeforeUnmount(close)
</script>

<template>
  <dialog ref="dialog" class="modal migoto-dialog" :class="{ 'workspace-dialog': icon }" :aria-label="title">
    <div class="modal-box" :class="{ compact: confirm }">
      <header>
        <span v-if="icon" class="dialog-icon"><AppIcon :name="icon" /></span>
        <h3>{{ title }}</h3>
        <span v-if="context" class="dialog-context" :title="context">{{ context }}</span>
        <button type="button" class="btn btn-ghost btn-sm btn-square" :aria-label="t('game.common.close')" @click="close">
          <AppIcon name="close" />
        </button>
      </header>
      <div class="dialog-body"><slot /></div>
      <footer v-if="confirm">
        <button type="button" class="btn btn-sm" @click="close">{{ t('game.common.cancel') }}</button>
        <button type="button" class="btn btn-sm btn-error" @click="close(); emit('confirm')">{{ confirm }}</button>
      </footer>
      <footer v-else-if="editing">
        <slot name="actions" :close="close">
          <span>{{ t('migoto.panel.editing') }}</span>
          <button type="button" class="btn btn-sm" @click="close">{{ t('migoto.panel.done') }}</button>
        </slot>
      </footer>
    </div>
  </dialog>
</template>

<style scoped>
.migoto-dialog .modal-box {
  display: flex;
  flex-direction: column;
  width: min(46rem, 94vw);
  max-width: none;
  max-height: 88dvh;
  padding: 0;
  overflow: hidden;
  background: var(--appearance-card, var(--color-base-100));
  color: var(--text);
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
}

.migoto-dialog .compact {
  width: min(27rem, 94vw);
}

header, footer {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  padding: 0.875rem 1.25rem;
}

header {
  justify-content: space-between;
  border-bottom: 1px solid var(--appearance-border);
}

h3 {
  margin: 0;
  font-size: 1.0625rem;
  font-weight: 600;
}

.dialog-body {
  container-type: inline-size;
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 1rem;
  overflow: auto;
  overflow-wrap: anywhere;
  padding: 1.25rem;
  font-size: 0.875rem;
}

footer {
  justify-content: flex-end;
  padding-top: 0;
}

footer span {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  margin-inline-end: auto;
}

/* 只为带游戏上下文的面板增加标题图标，确认框继续使用紧凑布局。 */
.workspace-dialog {
  --dialog-inset: clamp(0.875rem, 3vw, 1.375rem);
  border: 0;
}

.workspace-dialog[open] {
  background: light-dark(#111c1959, #060b0a99);
  backdrop-filter: blur(3px);
}

.workspace-dialog .modal-box {
  max-height: calc(100dvh - 2rem);
  box-shadow: 0 1.25rem 4rem #080e0d40;
}

.workspace-dialog header,
.workspace-dialog footer {
  flex: none;
  padding: 0.875rem var(--dialog-inset);
  background: var(--chrome);
}

.workspace-dialog header {
  justify-content: start;
  gap: 0.625rem;
}

.dialog-icon {
  display: grid;
  place-items: center;
  flex: none;
  width: 2rem;
  height: 2rem;
  border-radius: 0.55rem;
  background: var(--selection);
  color: var(--appearance-accent);
}

.dialog-icon svg { width: 1.125rem; }
.workspace-dialog h3 { flex: none; }
.workspace-dialog header .btn { margin-inline-start: auto; }

.dialog-context {
  padding-inline-start: 0.625rem;
  border-inline-start: 1px solid var(--appearance-border);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.workspace-dialog .dialog-body {
  padding: var(--dialog-inset);
  overscroll-behavior: contain;
  scrollbar-width: thin;
}

.workspace-dialog footer {
  gap: 0.5rem;
  flex-wrap: wrap;
  border-block-start: 1px solid var(--appearance-border);
}
</style>
