<script setup lang="ts">
import { markRaw, type Component } from 'vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import AppearanceSettings from '@/components/settings/appearance/AppearanceSettings.vue'
import GeneralSettings from '@/components/settings/general/GeneralSettings.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import { usePreferencesStore } from '@/stores/preferences'

const recoveryPage = { id: 'data-recovery', label: 'settings.navigation.dataRecovery' } as const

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

type PageId = (typeof groups)[number]['children'][number]['id']
type ComponentKey = Exclude<PageId, 'dxvk' | 'vkd3d'>

const syncComponents: Partial<Record<ComponentKey, Component>> = {
  appearance: AppearanceSettings,
  general: GeneralSettings,
}

const asyncLoaders: Record<Exclude<ComponentKey, 'appearance' | 'general'>, () => Promise<{ default: Component }>> = {
  'download-config': () => import('@/components/downloads/DownloadConfigSettings.vue'),
  'dependency-check': () => import('@/components/settings/general/DependencyCheckSettings.vue'),
  proton: () => import('@/components/settings/proton/ProtonSettings.vue'),
  '3dmigoto': () => import('@/components/settings/migoto/MigotoSettings.vue'),
  'resource-check': () => import('@/components/settings/maintenance/ResourceCheckSettings.vue'),
  'cache-management': () => import('@/components/settings/maintenance/cache/CacheManagementSettings.vue'),
  'version-check': () => import('@/components/settings/maintenance/VersionCheckSettings.vue'),
  'log-config': () => import('@/components/settings/diagnostics/LogConfig.vue'),
  'data-recovery': () => import('@/components/settings/maintenance/DataRecoverySettings.vue'),
  'system-info': () => import('@/components/settings/system/SystemInfoSettings.vue'),
}

const SKELETON_FALLBACK_DELAY_MS = 180

function componentKeyFor(pageId: PageId): ComponentKey {
  return pageId === 'dxvk' || pageId === 'vkd3d' ? 'proton' : pageId
}

const route = useRoute()
const preferences = usePreferencesStore()
const t = useUiText()
const { begin } = useNavigationProgress()
const resolvedPages = useState<Map<ComponentKey, Component>>('ssmt4-settings-pages', () =>
  markRaw(new Map(Object.entries(syncComponents) as [ComponentKey, Component][])))

const content = useTemplateRef<HTMLElement>('content')
const defaultPage = groups[0].children[0]
const current = computed(() => {
  const section = route.query.section === 'theme-language' ? 'general' : route.query.section
  for (const group of groups) {
    const page = group.children.find(child => child.id === section)
    if (page) return { group, page }
  }
  // 首次打开、旧链接或无效参数都展示默认子页。
  return { group: groups[0], page: defaultPage }
})

const initialId = current.value.page.id
const initialComponent = resolvedPages.value.get(componentKeyFor(initialId)) ?? null
const displayedPageId = ref<PageId | null>(initialComponent ? initialId : null)
const displayedComponent = shallowRef<Component | null>(initialComponent)
const loadingFallback = ref(false)
const pageProps = computed(() =>
  displayedPageId.value === 'dxvk' || displayedPageId.value === 'vkd3d' ? { kind: displayedPageId.value } : {})

let switchRevision = 0
let fallbackTimer: ReturnType<typeof setTimeout> | undefined
let releaseLoad: (() => void) | undefined

function clearPendingLoad() {
  if (fallbackTimer !== undefined) {
    clearTimeout(fallbackTimer)
    fallbackTimer = undefined
  }
  if (releaseLoad) {
    const done = releaseLoad
    releaseLoad = undefined
    done()
  }
}

async function activatePage(pageId: PageId) {
  const key = componentKeyFor(pageId)
  const cached = resolvedPages.value.get(key)
  const revision = ++switchRevision
  clearPendingLoad()

  if (cached) {
    loadingFallback.value = false
    displayedPageId.value = pageId
    displayedComponent.value = cached
    if (content.value) content.value.scrollTop = 0
    return
  }

  // 分块尚未就绪时保留上一页内容，避免出现空白闪屏；仅在耗时偏长时切换到整页骨架。
  const loader = asyncLoaders[key as keyof typeof asyncLoaders]
  releaseLoad = begin()
  fallbackTimer = setTimeout(() => {
    if (revision === switchRevision) loadingFallback.value = true
  }, SKELETON_FALLBACK_DELAY_MS)

  try {
    const mod = await loader()
    resolvedPages.value.set(key, mod.default)
    if (revision !== switchRevision) return
    loadingFallback.value = false
    displayedPageId.value = pageId
    displayedComponent.value = mod.default
    if (content.value) content.value.scrollTop = 0
  } catch {
    if (revision === switchRevision) loadingFallback.value = false
  } finally {
    if (revision === switchRevision) clearPendingLoad()
  }
}

useFeedbackNotice(() => preferences.readError && (current.value.page.id === 'appearance' || current.value.page.id === 'general') ? {
  type: 'error', title: t('settings.title'), text: t(preferences.readError),
  action: { label: t('settings.retry'), run: () => preferences.update(), disabled: () => preferences.busy },
} : undefined)

const expanded = reactive<Record<string, boolean>>(Object.fromEntries(groups.map(group => [group.id, true])))
// 通过历史记录进入另一子页时，立即展开父菜单并原子切换已就绪的目标子页。
watch(() => current.value, ({ group, page }) => {
  expanded[group.id] = true
  void activatePage(page.id)
}, { immediate: true })
onScopeDispose(() => {
  switchRevision++
  clearPendingLoad()
})
useHead(() => ({ title: t('settings.pageTitle', { page: t(current.value.page.label) }) }))
</script>

<template>
  <div class="settings">
    <nav class="settings__sidebar" aria-labelledby="settings-heading">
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

    <section ref="content" class="settings__content" aria-labelledby="settings-page-heading">
      <div class="settings__page">
        <SettingsPageSkeleton v-if="loadingFallback" />
        <component
          :is="displayedComponent"
          v-else-if="displayedComponent && displayedPageId"
          :key="displayedPageId"
          v-bind="pageProps"
        />
      </div>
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
  scrollbar-gutter: stable;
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

/* 弹性列容器保证子级 SettingsForm 与骨架屏始终撑满整个右侧视口高度，不随内容短时缩涨。 */
.settings__page {
  display: flex;
  flex-direction: column;
  min-block-size: 100%;
}

.settings__page > :deep(*) {
  flex: 1 0 auto;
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
</style>
