<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/list.css'
import type { SystemDependencies } from '@/desktop/bridge'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'

const groups = {
  required: { electron: 'Electron' },
  sessions: {
    systemdRun: 'systemd-run', systemctl: 'systemctl', systemdUser: 'systemd --user', cgroup: 'cgroup v2',
  },
  features: {
    libarchive: 'libarchive.so.13', bsdtar: 'bsdtar', getent: 'getent', umu: 'umu-run', vulkan: 'libvulkan.so.1',
    bwrap: 'bwrap', gamemode: 'gamemoderun', mangohud: 'mangohud', gamescope: 'gamescope', cp: '/usr/bin/cp',
  },
} as const
const tones = { available: 'badge-success', present: 'badge-info', unavailable: 'badge-warning', unknown: 'badge-ghost' } as const
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const canCheck = typeof desktop?.systemDependencies === 'function'
const t = useUiText()
const snapshot = shallowRef<SystemDependencies | null>(null)
const phase = ref<'idle' | 'desktopOnly' | 'checking' | 'complete' | 'failed'>(canCheck ? 'idle' : 'desktopOnly')

const results = computed(() => Object.entries(groups).map(([group, dependencies]) => ({
  group,
  rows: Object.entries(dependencies).map(([key, name]) => ({ key, name, status: snapshot.value?.[key] ?? 'unknown' })),
})))

async function refresh() {
  if (!desktop?.systemDependencies || phase.value === 'checking') return
  phase.value = 'checking'
  snapshot.value = null
  try {
    snapshot.value = await desktop.systemDependencies()
  } catch {
    phase.value = 'failed'
    return
  }
  phase.value = snapshot.value ? 'complete' : 'failed'
}
useInitialPageLoad(() => phase.value === 'checking')
onMounted(refresh)
</script>

<template>
  <!-- maintenance-settings 提供状态徽标依赖的语义色；缺少它时所有徽标都退回中性灰。 -->
  <SettingsForm class="maintenance-settings" :title="t('settings.dependencies.title')" :subtitle="t('settings.dependencies.description')">
    <template #action>
      <button v-if="canCheck" type="button" class="btn btn-sm" :disabled="phase === 'checking'" @click="refresh">
        {{ t('settings.system.refresh') }}
      </button>
    </template>
    <p class="dependency-message" :class="{ 'initial-loading-hint': !snapshot && phase === 'checking' }" role="status">{{ phase === 'idle' ? '' : t(`settings.dependencies.${phase}`) }}</p>
    <!-- 前两组项少并排一行，项多的「特定功能需要」跨满整行并内部再分两列。 -->
    <div class="dependency-groups" :aria-busy="phase === 'checking'">
      <AppearanceGroup v-for="{ group, rows } in results" :key="group" :title="t(`settings.dependencies.${group}`)"
        class="dependency-group" :class="`dependency-group--${group}`">
        <ul class="list dependency-list">
          <li v-for="{ key, name, status } in rows" :key="key" class="list-row" :data-status="status">
            <div class="list-col-grow dependency-detail">
              <strong>{{ name }}</strong>
              <p>{{ t(`settings.dependencies.${key}`) }}</p>
            </div>
            <span class="badge badge-sm badge-soft" :class="tones[status]">{{ t(`settings.dependencies.${status}`) }}</span>
          </li>
        </ul>
      </AppearanceGroup>
    </div>
  </SettingsForm>
</template>

<style scoped>
/* 宽屏固定两列；前两组各占一列，项多的「特定功能需要」跨满整行。 */
.dependency-groups {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 1rem;
}

.dependency-group--features { grid-column: 1 / -1; }

/* 同一行的分组等高：标题行固定，内容区吸收剩余高度。 */
.dependency-group {
  display: grid;
  grid-template-rows: auto minmax(0, 1fr);
}

.dependency-list,
.dependency-message {
  margin: 0;
  padding: 0;
}

.dependency-message {
  min-block-size: 1.5em;
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.dependency-group :deep(.appearance-group__body) {
  padding: 0.25rem var(--group-inset);
  align-content: start;
}

/* 只有跨满整行的分组内部再分两列；半幅宽的分组保持单列，说明才不会被挤成窄条。 */
.dependency-group--features .dependency-list {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0 1.5rem;
}

/* 窄屏退回单列。 */
@container (max-width: 52rem) {
  .dependency-groups,
  .dependency-group--features .dependency-list { grid-template-columns: minmax(0, 1fr); }
}

.list-row {
  align-items: start;
  gap: 0.75rem;
  padding: 0.625rem 0;
  border-block-start: 1px solid var(--appearance-border);
}

.list-row:first-child { border-block-start: 0; }

.dependency-detail {
  min-inline-size: 0;
  overflow-wrap: anywhere;
}

.dependency-detail strong {
  font-size: 0.9375rem;
  font-weight: 600;
}

.dependency-detail p {
  margin: 0.1875rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}

/* 状态徽标固定在行尾并靠右，不再随说明长度漂移。 */
.list-row .badge {
  flex: none;
  align-self: start;
  white-space: nowrap;
  transition: background-color 180ms ease, color 180ms ease, border-color 180ms ease;
}

@media (prefers-reduced-motion: reduce) {
  .list-row .badge {
    transition: none;
  }
}
</style>
