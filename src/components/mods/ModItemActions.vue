<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'

defineProps<{ name: string, enabled: boolean, disabled: boolean }>()
const emit = defineEmits<{ toggle: [] }>()
const id = useId()
const t = useUiText()
const menu = useTemplateRef<HTMLElement>('menu')
</script>

<template>
  <div class="row-actions">
    <button class="mod-switch" type="button" role="switch" :aria-checked="enabled" :aria-label="name"
      :title="t(enabled ? 'mods.local.actionDisable' : 'mods.local.actionEnable')" :disabled="disabled" @click="emit('toggle')" />
    <button class="more" type="button" :popovertarget="id" :aria-label="t('mods.workspace.more') + ' · ' + name"
      :title="t('mods.workspace.more')"><AppIcon name="more" /></button>
    <div :id="id" ref="menu" class="item-menu" popover @click="menu?.hidePopover?.()">
      <slot />
    </div>
  </div>
</template>

<style scoped>
/* 状态完全来自宿主快照，提交失败时开关无需回滚。 */
.row-actions { display: grid; align-content: center; justify-items: end; gap: .25rem; }
button { padding: 0; cursor: pointer; }
.mod-switch {
  display: flex;
  align-items: center;
  width: 2.13rem;
  height: 1.2rem;
  border: 1px solid currentColor;
  background: color-mix(in srgb, currentColor 15%, transparent);
  color: var(--appearance-muted);
  border-radius: 2rem;
}
.mod-switch::before {
  content: "";
  width: .82rem;
  height: .82rem;
  border-radius: 50%;
  margin-inline: .14rem;
  background: currentColor;
}
.mod-switch[aria-checked=true]:enabled { color: var(--appearance-accent); }
.mod-switch[aria-checked=true] { justify-content: end; }
.mod-switch:disabled { opacity: .55; }
.more { display: grid; place-items: center; border: 0; width: 2rem; height: 1.35rem; background: none; color: var(--muted); border-radius: .35rem; }
.more:hover { background: var(--hover); }
svg { width: 1.1rem; }
.item-menu {
  inset: auto;
  position-area: bottom span-left;
  position-try-fallbacks: flip-block, flip-inline;
  margin: .25rem 0;
  padding: .35rem;
  background: var(--surface);
  border: 1px solid var(--surface-border);
  border-radius: var(--radius-field);
  box-shadow: 0 .5rem 1rem #0003;
  color: var(--text);
}
.item-menu :slotted(button) { display: flex; width: 100%; min-height: 2.1rem; font-size: .84rem; justify-content: start; }
</style>
