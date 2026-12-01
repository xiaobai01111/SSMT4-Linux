<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import 'daisyui/components/card.css'
import AppIcon from '@/components/icons/AppIcon.vue'

const props = defineProps<{
  name: string
  url: string
  detail: string
  icon: 'home' | 'download' | 'folder' | 'monitor' | 'layers' | 'grid' | 'link'
  editable?: boolean
}>()
const emit = defineEmits<{ edit: [] }>()
const t = useUiText()

async function open(event: MouseEvent) {
  const desktop = window.ssmt4Desktop
  if (!desktop) return
  // 浏览器保留原生锚点及修饰键行为。桌面端在当前文档内等待系统浏览器回执。
  event.preventDefault()
  const notice = 'websites.openFailed'
  try {
    const reply = await desktop.openWebLink(props.url)
    if (reply === true) return
    if (reply !== false) throw reply
    showNotification('error', props.name, t(notice))
  } catch (cause) {
    showNotification('error', props.name, t(handledFailure('browser_open', cause, notice)))
  }
}
</script>

<template>
  <li class="card site-card">
    <a :href="url" target="_blank" rel="noopener noreferrer" :title="url" @click="open" @auxclick.middle="open">
      <span class="site-card__icon"><AppIcon :name="icon" /></span>
      <span class="site-card__text"><strong>{{ name }}</strong><small><bdi>{{ detail }}</bdi></small></span>
      <AppIcon class="site-card__external" name="external" />
    </a>
    <button v-if="editable" type="button" :aria-label="t('websites.editor.editNamed', { name })" :title="t('websites.editor.edit')" @click="emit('edit')">
      <AppIcon name="edit" />
    </button>
  </li>
</template>

<style scoped>
.site-card {
  display: flex; flex-direction: row; align-items: stretch; min-inline-size: 0;
  border: 1px solid var(--surface-border); border-radius: 0.75rem; background: var(--surface);
}
.site-card:focus-within, .site-card:hover { border-color: var(--site-accent, var(--focus)); }
.site-card a {
  flex: 1; display: flex; align-items: center; gap: 0.8rem; min-inline-size: 0;
  padding: 1rem; border-radius: inherit; color: inherit; text-decoration: none;
}
.site-card__icon {
  display: grid; flex: none; place-items: center; inline-size: 2.5rem; block-size: 2.5rem;
  border-radius: 0.65rem; background: color-mix(in srgb, var(--site-accent, var(--focus)) 13%, transparent);
  color: var(--site-accent, var(--focus));
}
.site-card__icon svg { inline-size: 1.25rem; block-size: 1.25rem; }
.site-card__text { display: grid; flex: 1; gap: 0.15rem; min-inline-size: 0; }
.site-card__text strong, .site-card__text small {
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.site-card__text strong { font-size: 0.9375rem; }
.site-card__text small { color: var(--muted); font-size: 0.8125rem; }
.site-card__external, button svg { flex: none; inline-size: 0.875rem; block-size: 0.875rem; color: var(--muted); }
.site-card button {
  display: grid; place-items: center; align-self: center; inline-size: 2rem; block-size: 2rem;
  margin-inline-end: 0.5rem; border: 0; border-radius: 0.375rem; background: transparent;
}
.site-card button:hover { background: var(--hover); }
</style>
