<script setup lang="ts">
import 'daisyui/components/badge.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { ModSection } from '@/features/mods/model'

defineProps<{
  activeSection: ModSection
  localModTotal?: number
  modsDirectory: string
}>()

const emit = defineEmits<{ selectSection: [section: ModSection] }>()
const t = useUiText()
const id = useId()

const navItems = [
  { id: 'local' as const, label: 'mods.nav.local', icon: 'folder' as const },
  { id: 'remote' as const, label: 'mods.nav.remote', icon: 'download' as const },
  { id: 'settings' as const, label: 'mods.nav.settings', icon: 'settings' as const },
]
</script>

<template>
  <nav class="mods__sidebar" :aria-labelledby="`${id}-heading`">
    <h1 :id="`${id}-heading`">{{ t('mods.title') }}</h1>

    <p class="mods-sidebar__label">{{ t('mods.nav.title') }}</p>
    <ul class="mods-sidebar__menu sidebar-menu">
      <li v-for="item in navItems" :key="item.id">
        <button
          type="button"
          :aria-current="activeSection === item.id ? 'page' : undefined"
          @click="emit('selectSection', item.id)"
        >
          <AppIcon :name="item.icon" />
          <span class="sidebar-item__label">{{ t(item.label) }}</span>
          <span v-if="item.id === 'local' && localModTotal !== undefined" class="badge badge-xs badge-ghost tabular-nums">{{ localModTotal }}</span>
        </button>
      </li>
    </ul>

    <div class="sidebar-context">
      <NuxtLink class="sidebar-shortcut" :to="{ name: 'settings', query: { section: '3dmigoto' } }">
        <AppIcon name="shield" />
        <span>{{ t('mods.settings.openMigotoManager') }}</span>
        <AppIcon name="external" />
      </NuxtLink>
      <p v-if="modsDirectory" class="sidebar-path">
        <span class="sidebar-path__label">{{ t('migoto.paths.mods') }}</span>
        <code class="technical" dir="ltr">{{ modsDirectory }}</code>
      </p>
    </div>
  </nav>
</template>

<style scoped>
/* 侧栏只承担分区导航；当前游戏与开关状态统一由顶部工作区头展示，避免同一份状态出现两次。 */
.mods__sidebar {
  display: flex;
  flex-direction: column;
  padding: 2rem clamp(0.75rem, 1.5vw, 1.5rem);
  border-inline-end: 1px solid var(--surface-border);
  background: var(--sidebar);
  overflow: auto;
}

h1 {
  margin: 0 0 1.5rem 0.625rem;
  font-size: 1.5rem;
}

.mods-sidebar__label {
  margin: 0 0 0.375rem 0.75rem;
  color: var(--muted);
  font-size: 0.75rem;
  font-weight: 600;
  letter-spacing: 0.04em;
}

.mods-sidebar__menu {
  display: grid;
  gap: 0.125rem;
  margin: 0;
  padding: 0;
  list-style: none;
}

.mods-sidebar__menu button {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  inline-size: 100%;
  padding: 0.5rem 0.75rem;
  border: 0;
  border-radius: 0.375rem;
  background: transparent;
  color: var(--muted);
  font-size: 0.875rem;
  text-align: start;
}

.mods-sidebar__menu button:hover {
  background: var(--hover);
}

.mods-sidebar__menu button[aria-current='page'] {
  background: var(--selected);
  color: var(--focus);
  font-weight: 600;
}

.mods-sidebar__menu svg {
  inline-size: 1rem;
  block-size: 1rem;
  flex: none;
}

.sidebar-item__label {
  min-inline-size: 0;
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sidebar-shortcut {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  padding: 0.5rem 0.75rem;
  border-radius: 0.375rem;
  color: var(--muted);
  font-size: 0.8125rem;
  text-decoration: none;
}

.sidebar-shortcut:hover {
  background: var(--hover);
}

.sidebar-shortcut span {
  min-inline-size: 0;
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sidebar-shortcut svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

/* 受管目录常驻侧栏底部：它是这一页唯一需要随时查看的路径。 */
.sidebar-context {
  display: grid;
  gap: 0.5rem;
  margin-block-start: auto;
}

.sidebar-path {
  display: grid;
  gap: 0.25rem;
  margin: 0;
  padding: 0 0.75rem;
  color: var(--muted);
  font-size: 0.75rem;
}

.sidebar-path__label {
  font-weight: 600;
}

.sidebar-path code {
  color: var(--text);
  overflow-wrap: anywhere;
}

.technical {
  font-family: ui-monospace, monospace;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

@media (max-width: 36rem) {
  .mods__sidebar {
    padding: 1rem 0.5rem;
  }

  .mods-sidebar__menu button {
    padding: 0.625rem 0.5rem;
  }
}
</style>
