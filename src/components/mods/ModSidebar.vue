<script setup lang="ts">
import 'daisyui/components/badge.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { GameModSummary, ModSection } from '@/features/mods/model'

const props = defineProps<{
  activeSection: ModSection
  localModTotal: number
  globalEnabled: boolean
  selectedEntry?: GameModSummary
  modsDirectory: string
}>()

const emit = defineEmits<{ selectSection: [section: ModSection] }>()
const t = useUiText()
const id = useId()

const navItems = [
  { id: 'local' as const, label: 'mods.nav.local' },
  { id: 'remote' as const, label: 'mods.nav.remote' },
  { id: 'settings' as const, label: 'mods.nav.settings' },
]

// 折叠树分组交互沿用设置页菜单习惯，默认全部展开便于直达。
const expanded = reactive({ nav: true, workspace: true })
const deploymentReady = computed(() => Boolean(props.selectedEntry?.importer?.deployment))
const gameToggleStatus = computed(() => {
  if (!props.selectedEntry) return 'mods.sidebar.noGame'
  if (!props.selectedEntry.importer) return 'mods.sidebar.noImporter'
  return props.selectedEntry.migotoEnabled ? 'mods.sidebar.gameEnabled' : 'mods.sidebar.gameDisabled'
})
</script>

<template>
  <nav class="mods__sidebar" :aria-labelledby="`${id}-heading`">
    <h1 :id="`${id}-heading`">{{ t('mods.title') }}</h1>

    <ul class="mods-sidebar__groups">
      <li>
        <button
          type="button"
          class="mods-sidebar__group"
          :aria-controls="`${id}-menu`"
          :aria-expanded="expanded.nav"
          @click="expanded.nav = !expanded.nav"
        >
          <AppIcon name="layers" />
          {{ t('mods.nav.title') }}
          <AppIcon name="chevron" class="mods-sidebar__chevron" />
        </button>

        <ul v-show="expanded.nav" :id="`${id}-menu`" class="mods-sidebar__children sidebar-menu">
          <li v-for="item in navItems" :key="item.id">
            <button
              type="button"
              :aria-current="activeSection === item.id ? 'page' : undefined"
              @click="emit('selectSection', item.id)"
            >
              <span class="sidebar-item__label">{{ t(item.label) }}</span>
              <span v-if="item.id === 'local'" class="badge badge-xs badge-ghost tabular-nums">{{ localModTotal }}</span>
            </button>
          </li>
        </ul>
      </li>

      <li class="sidebar-context">
        <button
          type="button"
          class="mods-sidebar__group"
          :aria-controls="`${id}-workspace`"
          :aria-expanded="expanded.workspace"
          @click="expanded.workspace = !expanded.workspace"
        >
          <AppIcon name="shield" />
          {{ t('mods.sidebar.workspaceTitle') }}
          <AppIcon name="chevron" class="mods-sidebar__chevron" />
        </button>

        <div v-show="expanded.workspace" :id="`${id}-workspace`" class="mods-sidebar__children">
          <dl class="context-list">
            <div class="context-row">
              <dt>{{ t('mods.overview.currentGame') }}</dt>
              <dd>{{ selectedEntry?.displayName ?? t('mods.overview.noGames') }}</dd>
            </div>
            <div class="context-row">
              <dt>{{ t('mods.sidebar.globalStatus') }}</dt>
              <dd>
                <span class="badge badge-xs" :class="globalEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
                  {{ t(globalEnabled ? 'mods.sidebar.gameEnabled' : 'mods.sidebar.gameDisabled') }}
                </span>
              </dd>
            </div>
            <div class="context-row">
              <dt>{{ t('mods.sidebar.gameStatus') }}</dt>
              <dd>
                <span class="badge badge-xs" :class="selectedEntry?.migotoEnabled ? 'badge-soft badge-success' : 'badge-ghost'">
                  {{ t(gameToggleStatus) }}
                </span>
              </dd>
            </div>
            <div class="context-row">
              <dt>{{ t('mods.sidebar.deployment') }}</dt>
              <dd>
                <span class="badge badge-xs" :class="deploymentReady ? 'badge-soft badge-success' : 'badge-ghost'">
                  {{ t(deploymentReady ? 'mods.sidebar.deployed' : 'mods.sidebar.notDeployed') }}
                </span>
              </dd>
            </div>
            <div v-if="modsDirectory" class="context-path">
              <dt>{{ t('migoto.paths.mods') }}</dt>
              <dd class="technical" dir="ltr">{{ modsDirectory }}</dd>
            </div>
          </dl>

          <NuxtLink class="sidebar-shortcut" :to="{ name: 'settings', query: { section: '3dmigoto' } }">
            <span>{{ t('mods.settings.openMigotoManager') }}</span>
            <AppIcon name="external" />
          </NuxtLink>
        </div>
      </li>
    </ul>
  </nav>
</template>

<style scoped>
/* 左侧菜单采用与 SettingsView 完全一致的通高侧栏、折叠树分组、竖向引导线与选中底色。 */
.mods__sidebar {
  padding: 2rem clamp(0.75rem, 1.5vw, 1.5rem);
  border-inline-end: 1px solid var(--surface-border);
  background: var(--sidebar);
  overflow: auto;
}

h1, ul {
  margin: 0;
}

h1 {
  margin: 0 0 1.5rem 0.625rem;
  font-size: 1.5rem;
}

ul {
  padding: 0;
  list-style: none;
}

.mods-sidebar__groups {
  display: grid;
  gap: 1rem;
}

.mods-sidebar__group,
.mods-sidebar__children button,
.sidebar-shortcut {
  border-radius: 0.375rem;
  font-size: 0.875rem;
}

.mods-sidebar__group {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  inline-size: 100%;
  padding: 0.5rem 0.625rem;
  border: 0;
  background: transparent;
  font-weight: 600;
  text-align: start;
}

.mods-sidebar__group svg,
.sidebar-shortcut svg {
  inline-size: 1rem;
  flex: none;
  color: var(--muted);
}

.mods-sidebar__chevron {
  margin-inline-start: auto;
}

.mods-sidebar__group[aria-expanded='false'] .mods-sidebar__chevron {
  transform: rotate(-90deg);
}

.mods-sidebar__children {
  margin: 0.25rem 0 0 1.125rem;
  padding-inline-start: 0.5rem;
  border-inline-start: 1px solid var(--surface-border);
}

.mods-sidebar__children button {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  inline-size: 100%;
  padding: 0.5rem 0.75rem;
  border: 0;
  background: transparent;
  color: var(--muted);
  text-align: start;
}

.mods-sidebar__group:hover,
.mods-sidebar__children button:hover,
.sidebar-shortcut:hover {
  background: var(--hover);
}

.mods-sidebar__children button[aria-current='page'] {
  background: var(--selected);
  color: var(--focus);
  font-weight: 600;
}

.sidebar-item__label {
  min-inline-size: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.context-list {
  display: grid;
  gap: 0.5rem;
  margin: 0;
  padding: 0.375rem 0.5rem 0.25rem 0.75rem;
}

.context-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  font-size: 0.8125rem;
}

.context-row dt,
.context-path dt {
  color: var(--muted);
}

.context-row dd {
  margin: 0;
  font-weight: 550;
  text-align: end;
}

.context-path {
  display: grid;
  gap: 0.25rem;
  padding-block-start: 0.25rem;
  font-size: 0.75rem;
}

.context-path dd {
  margin: 0;
  color: var(--text);
  overflow-wrap: anywhere;
}

.sidebar-shortcut {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  margin-block-start: 0.375rem;
  padding: 0.5rem 0.75rem;
  color: var(--muted);
  text-decoration: none;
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

  .mods-sidebar__group {
    gap: 0.25rem;
    padding-inline: 0.25rem;
  }

  .mods-sidebar__children {
    margin-inline-start: 0.625rem;
    padding-inline-start: 0.25rem;
  }

  .mods-sidebar__children button {
    padding: 0.625rem 0.5rem;
  }
}
</style>
