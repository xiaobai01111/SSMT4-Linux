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
onMounted(refresh)
</script>

<template>
  <SettingsForm :title="t('settings.dependencies.title')" :subtitle="t('settings.dependencies.description')">
    <template #action>
      <button v-if="canCheck" type="button" class="btn" :disabled="phase === 'checking'" @click="refresh">
        {{ t('settings.system.refresh') }}
      </button>
    </template>
    <p class="dependency-message" role="status">{{ phase === 'idle' ? '' : t(`settings.dependencies.${phase}`) }}</p>
    <div class="dependency-groups" :aria-busy="phase === 'checking'">
      <AppearanceGroup v-for="{ group, rows } in results" :key="group" :title="t(`settings.dependencies.${group}`)">
        <ul class="list dependency-list">
          <li v-for="{ key, name, status } in rows" :key="key" class="list-row">
            <div class="list-col-grow dependency-detail">
              <strong>{{ name }}</strong>
              <p>{{ t(`settings.dependencies.${key}`) }}</p>
            </div>
            <span class="badge badge-soft" :class="tones[status]">{{ t(`settings.dependencies.${status}`) }}</span>
          </li>
        </ul>
      </AppearanceGroup>
    </div>
  </SettingsForm>
</template>

<style scoped>
.dependency-groups {
  display: grid;
  gap: inherit;
}

.dependency-list,
.dependency-message {
  margin: 0;
  padding: 0;
}

.list-row {
  align-items: start;
  padding-inline: 0;
}

.dependency-detail {
  min-inline-size: 0;
  overflow-wrap: anywhere;
}

.dependency-detail p {
  margin: 0.25rem 0 0;
  color: var(--appearance-muted);
  font-size: 0.9rem;
}
</style>
