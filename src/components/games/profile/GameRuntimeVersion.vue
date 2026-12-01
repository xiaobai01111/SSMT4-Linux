<script setup lang="ts">
import type { LocalProton, ProtonLibrary, VersionKind } from '@/desktop/bridge'
import { localOptions } from '@/features/runtime/proton'
import { useVersionList } from '@/composables/settings/useProtonManager'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{ kind: VersionKind, label: string, disabled?: boolean }>()
const mode = defineModel<string>({ required: true })
const t = useUiText()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const bridge = desktop?.[props.kind]
const managerLabels = { proton: 'game.runtime.protonManager', dxvk: 'game.runtime.dxvkManager', vkd3d: 'game.runtime.vkd3dManager' }
const jobs = useVersionJobsStore()
const { data, loading, error, refresh } = useVersionList<ProtonLibrary | null>(bridge?.local, null, 'game.runtime.readVersionsFailed')
useFeedbackNotice(() => error.value ? {
  type: 'error', title: props.label, text: t(error.value),
  action: { label: t('game.common.retry'), run: refresh, disabled: () => loading.value },
} : undefined)
const modes: Record<string, string> = props.kind === 'proton'
  ? { default: 'game.runtime.protonAuto', ge: 'game.runtime.geProton', experimental: 'game.runtime.protonExperimental', custom: 'game.runtime.customProton' }
  : { auto: 'game.runtime.auto', bundled: 'game.runtime.bundled', disabled: 'game.runtime.disabled' }

// 受管版本用附件 ID 跨目录迁移，外部 Proton 用已登记的规范路径。
function versionKey(item: LocalProton) {
  return item.managed ? 'local:' + item.id : 'path:' + item.path
}

const options = computed(() => {
  const usable = data.value?.versions.filter(item => !item.missing && item.packageType !== 'source') ?? []
  return localOptions(usable, t).map((item, index) => ({
    value: versionKey(usable[index]!), label: item.label,
  }))
})
const missing = computed(() => !Object.hasOwn(modes, mode.value) && !options.value.some(item => item.value === mode.value))
const message = computed(() => {
  if (!bridge) return 'game.runtime.desktopLocalVersions'
  if (loading.value) return 'game.common.loading'
  return options.value.length ? '' : 'game.runtime.noLocalVersions'
})

onMounted(() => void refresh())
watch(() => jobs.completed[props.kind], () => void refresh())
</script>

<template>
  <div class="editor-field">
    <label class="editor-field">{{ label }}
      <select v-model="mode" class="select select-sm" :disabled="disabled">
        <option v-for="(name, value) in modes" :key="value" :value="value">{{ t(name) }}</option>
        <option v-if="missing" :value="mode" disabled>{{ t('game.runtime.missingVersion', { mode }) }}</option>
        <optgroup v-if="options.length" :label="t('game.runtime.localVersions')">
          <option v-for="item in options" :key="item.value" :value="item.value">{{ item.label }}</option>
        </optgroup>
      </select>
    </label>
    <p v-if="!error && message" class="editor-help" role="status">{{ t(message) }}</p>
    <slot />
    <div v-if="bridge" class="editor-actions">
      <NuxtLink class="btn btn-xs" :to="{ name: 'settings', query: { section: kind } }">{{ t(managerLabels[kind]) }}</NuxtLink>
    </div>
  </div>
</template>
