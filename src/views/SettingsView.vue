<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import GeneralSettings from '@/components/settings/general/GeneralSettings.vue'
import DependencyCheckSettings from '@/components/settings/general/DependencyCheckSettings.vue'
import DownloadConfigSettings from '@/components/downloads/DownloadConfigSettings.vue'
import AppearanceSettings from '@/components/settings/appearance/AppearanceSettings.vue'
import ProtonSettings from '@/components/settings/proton/ProtonSettings.vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import ResourceCheckSettings from '@/components/settings/maintenance/ResourceCheckSettings.vue'
import CacheManagementSettings from '@/components/settings/maintenance/cache/CacheManagementSettings.vue'
import VersionCheckSettings from '@/components/settings/maintenance/VersionCheckSettings.vue'
import DataRecoverySettings from '@/components/settings/maintenance/DataRecoverySettings.vue'
import { usePreferencesStore } from '@/stores/preferences'
import SystemInfoSettings from '@/components/settings/system/SystemInfoSettings.vue'
import LogConfig from '@/components/settings/diagnostics/LogConfig.vue'

const recoveryPage = { id: 'data-recovery', label: 'settings.navigation.dataRecovery' } as const
const recovery = useState<boolean>('metadata-recovery', () => false)

// 子项标识用于设置页的深链接，调整显示名称或分组时仍可沿用原地址。
const groups = [
  {
    id: 'general', label: 'settings.navigation.general', icon: 'settings',
    children: [
      { id: 'appearance', label: 'settings.navigation.appearance' },
      { id: 'general', label: 'settings.navigation.generalSettings' },
      { id: 'download-config', label: 'settings.navigation.downloads' },
      { id: 'dependency-check', label: 'settings.dependencies.title' },
    ],
  },
  {
    id: 'resources', label: 'settings.navigation.resources', icon: 'layers',
    children: [
      { id: 'proton', label: 'settings.navigation.proton' },
      { id: 'dxvk', label: 'settings.navigation.dxvk' },
      { id: 'vkd3d', label: 'settings.navigation.vkd3d' },
      { id: '3dmigoto', label: 'settings.navigation.migoto' },
    ],
  },
  {
    id: 'maintenance', label: 'settings.navigation.maintenance', icon: 'monitor',
    children: [
      { id: 'version-check', label: 'settings.navigation.versionCheck' },
      { id: 'resource-check', label: 'settings.navigation.resourceCheck' },
      { id: 'cache-management', label: 'settings.navigation.cache' },
      { id: 'log-config', label: 'settings.navigation.logs' },
      recoveryPage,
    ],
  },
  {
    id: 'system', label: 'settings.navigation.system', icon: 'monitor',
    children: [{ id: 'system-info', label: 'settings.navigation.systemInfo' }],
  },
] as const

const route = useRoute()
const preferences = usePreferencesStore()
const t = useUiText()
const defaultPage = groups[0].children[0]
const current = computed(() => {
  if (recovery.value) return { group: groups[2], page: recoveryPage }
  const section = route.query.section === 'theme-language' ? 'general' : route.query.section
  for (const group of groups) {
    const page = group.children.find(child => child.id === section)
    if (page) return { group, page }
  }
  // 首次打开、旧链接或无效参数都展示默认子页。
  return { group: groups[0], page: defaultPage }
})

useFeedbackNotice(() => preferences.readError && (current.value.page.id === 'appearance' || current.value.page.id === 'general') ? {
  type: 'error', title: t('settings.title'), text: t(preferences.readError),
  action: { label: t('settings.retry'), run: () => preferences.update(), disabled: () => preferences.busy },
} : undefined)

const expanded = reactive<Record<string, boolean>>(Object.fromEntries(groups.map(group => [group.id, true])))
// 通过历史记录进入另一子页时，展开其父菜单，保留其他分组的折叠状态。
watch(current, ({ group }) => { expanded[group.id] = true })
useHead(() => ({ title: t('settings.pageTitle', { page: t(current.value.page.label) }) }))
</script>

<template>
  <div class="settings" :class="{ 'settings--recovery': recovery }">
    <nav v-if="!recovery" class="settings__sidebar" aria-labelledby="settings-heading">
      <h1 id="settings-heading">{{ t('settings.title') }}</h1>
      <ul class="settings__groups">
        <li v-for="group in groups" :key="group.id">
          <button
            type="button"
            class="settings__group"
            :aria-controls="`settings-menu-${group.id}`"
            :aria-expanded="expanded[group.id]"
            @click="expanded[group.id] = !expanded[group.id]"
          >
            <AppIcon :name="group.icon" />
            {{ t(group.label) }}
            <AppIcon name="chevron" class="settings__chevron" />
          </button>
          <ul v-show="expanded[group.id]" :id="`settings-menu-${group.id}`" class="settings__children">
            <li v-for="page in group.children" :key="page.id">
              <NuxtLink
                :to="{ name: 'settings', query: page.id === defaultPage.id ? {} : { section: page.id } }"
                :aria-current-value="current.page.id === page.id ? 'page' : 'false'"
              >
                {{ t(page.label) }}
              </NuxtLink>
            </li>
          </ul>
        </li>
      </ul>
    </nav>

    <section :key="current.page.id" class="settings__content" aria-labelledby="settings-page-heading">
      <AppearanceSettings v-if="current.page.id === 'appearance'" />
      <GeneralSettings v-else-if="current.page.id === 'general'" />
      <DownloadConfigSettings v-else-if="current.page.id === 'download-config'" />
      <DependencyCheckSettings v-else-if="current.page.id === 'dependency-check'" />
      <ProtonSettings v-else-if="current.page.id === 'proton'" />
      <ProtonSettings v-else-if="current.page.id === 'dxvk'" kind="dxvk" />
      <ProtonSettings v-else-if="current.page.id === 'vkd3d'" kind="vkd3d" />
      <MigotoSettings v-else-if="current.page.id === '3dmigoto'" />
      <ResourceCheckSettings v-else-if="current.page.id === 'resource-check'" />
      <CacheManagementSettings v-else-if="current.page.id === 'cache-management'" />
      <VersionCheckSettings v-else-if="current.page.id === 'version-check'" />
      <LogConfig v-else-if="current.page.id === 'log-config'" />
      <DataRecoverySettings v-else-if="current.page.id === 'data-recovery'" />
      <SystemInfoSettings v-else-if="current.page.id === 'system-info'" />
    </section>
  </div>
</template>

<style scoped>
.settings {
  display: grid;
  flex: 1;
  grid-template-columns: clamp(11.5rem, 21vw, 16rem) minmax(0, 1fr);
  block-size: calc(100dvh - var(--titlebar-height) - 2px);
  min-inline-size: 0;
}

.settings__sidebar,
.settings__content {
  overflow: auto;
}

.settings__sidebar {
  padding: 2rem clamp(0.75rem, 1.5vw, 1.5rem);
  border-inline-end: 1px solid var(--surface-border);
  background: var(--sidebar);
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

.settings__groups {
  display: grid;
  gap: 1rem;
}

.settings__group,
.settings__children a {
  border-radius: 0.375rem;
  font-size: 0.875rem;
}

.settings__group {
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

.settings__group svg {
  inline-size: 1rem;
  flex: none;
  color: var(--muted);
}

.settings__chevron {
  margin-inline-start: auto;
}

.settings__group[aria-expanded="false"] .settings__chevron {
  transform: rotate(-90deg);
}

.settings__children {
  margin: 0.25rem 0 0 1.125rem;
  padding-inline-start: 0.5rem;
  border-inline-start: 1px solid var(--surface-border);
}

.settings__children a {
  display: block;
  padding: 0.5rem 0.75rem;
  color: var(--muted);
  text-decoration: none;
}

.settings__group:hover, .settings__children a:hover {
  background: var(--hover);
}

.settings__children a[aria-current="page"] {
  background: var(--selected);
  color: var(--focus);
  font-weight: 600;
}

.settings__content {
  padding: 0.5rem clamp(0.5rem, 0.9vw, 1rem);
  scrollbar-width: thin;
}

@media (max-width: 36rem) {
  .settings {
    grid-template-columns: 8rem minmax(0, 1fr);
  }

  .settings__sidebar {
    padding: 1rem 0.5rem;
  }

  .settings__group {
    gap: 0.25rem;
    padding-inline: 0.25rem;
  }

  .settings__children {
    margin-inline-start: 0.625rem;
    padding-inline-start: 0.25rem;
  }

  .settings__children a {
    padding: 0.625rem 0.5rem;
  }
}

.settings--recovery {
  grid-template-columns: minmax(0, 1fr);
}
</style>
