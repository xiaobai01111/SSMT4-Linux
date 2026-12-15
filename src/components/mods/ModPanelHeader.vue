<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import { resolveModSection } from '@/features/mods/model'

const t = useUiText()
const route = useRoute()
const router = useRouter()
const tabs = [
  { id: 'local', icon: 'box' },
  { id: 'remote', icon: 'download' },
  { id: 'settings', icon: 'settings' },
] as const
const active = computed(() => resolveModSection(route.query.tab))

// 旧链接只决定游戏和页面分区，移除已停用的加载器、目录参数。
function switchSection(section: typeof tabs[number]['id']) {
  const query = { ...route.query }
  delete query.mode
  delete query.workspace
  if (section === 'local') delete query.tab
  else query.tab = section
  void router.replace({ name: 'mods', query })
}
</script>

<template>
  <header class="mod-panel-head">
    <nav :aria-label="t('mods.nav.title')" class="mod-tabs">
      <button v-for="item in tabs" :key="item.id" type="button"
        :aria-current="active === item.id ? 'page' : undefined" @click="switchSection(item.id)">
        <AppIcon :name="item.icon" />{{ t(`mods.nav.${item.id}`) }}
      </button>
    </nav>
    <div v-if="$slots.default" class="mod-actions"><slot /></div>
  </header>
</template>

<style scoped>
/* 分区和各自的主操作共用一行，空间不够时按组换行，避免文字重叠。 */
.mod-panel-head, .mod-tabs, .mod-actions, button { display: flex; align-items: center; }
/* 横幅的渐变延伸到导航下方，所有按钮必须位于同一绘制层。 */
.mod-panel-head {
  position: relative;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: .25rem .75rem;
  border-bottom: 1px solid var(--appearance-border);
  margin-bottom: 1.25rem;
}
.mod-tabs { gap: clamp(.875rem, 2.2vw, 2rem); }
button {
  position: relative;
  gap: .6rem;
  color: var(--muted);
  padding: 0;
  height: 3.75rem;
  border: 0;
  background: transparent;
  cursor: pointer;
  font-size: .9375rem;
  font-weight: 550;
}
button:hover { color: var(--text); }
button[aria-current] { color: var(--appearance-accent); }
button[aria-current]::after {
  position: absolute;
  content: "";
  inset: auto 0 -1px;
  height: 3px;
  border-radius: 4px;
  background: currentColor;
}
.mod-actions { flex-wrap: wrap; padding: .55rem 0; min-width: 0; gap: .5rem; }
.mod-panel-head :deep(svg) { width: 1.05rem; height: 1.05rem; flex: none; }
.mod-actions :deep(.btn) { min-height: 2.25rem; font-size: .84rem; }
@container (max-width: 32rem) {
  .mod-tabs { width: 100%; justify-content: space-between; }
  button { gap: .3rem; font-size: .83rem; }
}
@container (max-width: 23rem) {
  button svg { display: none; }
}
</style>
