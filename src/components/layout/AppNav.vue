<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import { routeDefinitions } from '@/router'
import { usePreferencesStore } from '@/stores/preferences'

const preferences = usePreferencesStore()
const links = computed(() => routeDefinitions.filter(route =>
  route.navKey && !route.path.includes(':') && (route.name !== 'websites' || preferences.appearance.showLinks)))
const windowActions = [
  { icon: 'minimize', key: 'app.window.minimize' },
  { icon: 'maximize', key: 'app.window.maximize' },
  { icon: 'close', key: 'app.window.close' },
] as const

const t = useUiText()

// Electron 和安装的网页应用均可提供这个标准接口，窗口尺寸变化时以系统状态为准。
type WindowOverlay = EventTarget & { readonly visible: boolean }
const overlay = import.meta.client
  ? (navigator as Navigator & { windowControlsOverlay?: WindowOverlay }).windowControlsOverlay
  : undefined
const nativeControls = ref(overlay?.visible ?? false)
function updateControls() {
  nativeControls.value = overlay?.visible ?? false
}
onMounted(() => {
  updateControls()
  overlay?.addEventListener('geometrychange', updateControls)
})
onBeforeUnmount(() => overlay?.removeEventListener('geometrychange', updateControls))
</script>

<template>
  <header class="titlebar" :class="{ 'titlebar--native': nativeControls }">
    <nav class="titlebar__nav" :aria-label="t('app.navigation.main')">
      <NuxtLink v-for="route in links" :key="route.name" :to="{ name: route.name }" class="titlebar__tab">
        <AppIcon v-if="route.name === 'home'" name="home" />
        <AppIcon v-if="route.name === 'mods'" name="box" />
        <AppIcon v-if="route.name === 'websites'" name="link" />
        {{ t(route.navKey ?? '') }}
      </NuxtLink>
    </nav>

    <div class="titlebar__actions">
      <NuxtLink :to="{ name: 'downloads' }" :aria-label="t('app.navigation.downloads')" :title="t('app.navigation.downloads')">
        <AppIcon name="download" />
      </NuxtLink>
      <NuxtLink :to="{ name: 'library' }" :aria-label="t('app.navigation.gameLibrary')" :title="t('app.navigation.gameLibrary')">
        <AppIcon name="grid" />
      </NuxtLink>
      <NuxtLink :to="{ name: 'settings' }" :aria-label="t('app.navigation.settings')" :title="t('app.navigation.settings')">
        <AppIcon name="settings" />
      </NuxtLink>
      <div class="titlebar__window" role="group" :aria-label="t('app.window.controls')">
        <button v-for="action in windowActions" :key="action.icon" type="button" :aria-label="t(action.key)" disabled>
          <AppIcon :name="action.icon" />
        </button>
      </div>
    </div>
  </header>
</template>

<style scoped>
.titlebar {
  z-index: 1;
  display: flex;
  justify-content: space-between;
  flex: none;
  block-size: var(--titlebar-height);
  border-block-end: 1px solid var(--surface-border);
  background: var(--titlebar);
  font-size: 0.875rem;
}

/* 桌面环境决定系统按钮所在的一侧，交互元素须留在可点击的安全区域内。 */
.titlebar--native {
  margin-left: env(titlebar-area-x, 0px);
  width: env(titlebar-area-width, 100%);
  -webkit-app-region: drag;
}

.titlebar--native :is(a, button) {
  -webkit-app-region: no-drag;
}

.titlebar--native .titlebar__window {
  display: none;
}

.titlebar__nav,
.titlebar__actions,
.titlebar__window {
  display: flex;
  align-items: stretch;
}

.titlebar__tab,
.titlebar__actions :is(a, button) {
  display: flex;
  align-items: center;
  justify-content: center;
  border: 0;
  background: transparent;
  color: var(--muted);
}

.titlebar__tab {
  gap: 0.625rem;
  padding-inline: clamp(0.625rem, 1vw, 1.125rem);
  border-radius: 0 0 0.375rem 0.375rem;
  text-decoration: none;
  white-space: nowrap;
}

.titlebar__tab:hover,
.titlebar__actions :is(a, button:enabled):hover {
  background: var(--hover);
  color: var(--text);
}

.titlebar__tab[aria-current="page"],
.titlebar__actions a[aria-current="page"] {
  background: var(--selected);
  color: var(--text);
  font-weight: 650;
}

.titlebar__tab svg {
  inline-size: 1rem;
  block-size: 1rem;
}

.titlebar__actions :is(a, button) {
  inline-size: clamp(1.875rem, 2.7vw, 3.375rem);
  padding: 0;
}

.titlebar__actions svg {
  inline-size: 0.875rem;
  block-size: 0.875rem;
}

.titlebar__window button:disabled {
  color: var(--muted);
}

@media (max-width: 30rem) {
  .titlebar__window {
    display: none;
  }

  .titlebar__tab {
    gap: 0.25rem;
    padding-inline: 0.375rem;
  }
}
</style>
