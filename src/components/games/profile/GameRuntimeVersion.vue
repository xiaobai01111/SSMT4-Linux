<script setup lang="ts">
import type { LocalProton, ProtonLibrary, VersionKind } from '@/desktop/bridge'
import { localOptions } from '@/features/runtime/proton'
import { versionLibraryForStorage } from '@/features/runtime/versionLibraries'
import { runtimeForm } from '@/features/games/runtimeForm'
import { useVersionList } from '@/composables/settings/useProtonManager'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{ kind: VersionKind, label: string, disabled?: boolean }>()
const mode = defineModel<string>({ required: true })
const t = useUiText()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const component = versionLibraryForStorage(props.kind)
const bridge = component?.actions.includes('local') ? desktop?.versions : undefined
const catalog = runtimeForm.form?.versions[props.kind]
const jobs = useVersionJobsStore()
const read = bridge && component ? () => bridge.local(component.id) : undefined
const { data, loading, error, refresh } = useVersionList<ProtonLibrary | null>(read, null, 'game.runtime.readVersionsFailed')
useFeedbackNotice(() => error.value ? {
  type: 'error', title: props.label, text: t(error.value),
  action: { label: t('game.common.retry'), run: refresh, disabled: () => loading.value },
} : undefined)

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
// 过往选择即便已不再接受新分配，也要保留其显示值，直到用户主动改选。
const visibleModes = computed(() => catalog?.options.filter(item =>
  item.value === mode.value || !item.scope || (!bridge && item.scope === 'browser')))
const missing = computed(() => !visibleModes.value?.some(item => item.value === mode.value)
  && !options.value.some(item => item.value === mode.value))
const message = computed(() => {
  if (!bridge) return 'game.runtime.desktopLocalVersions'
  if (loading.value) return 'game.common.loading'
  return options.value.length ? '' : 'game.runtime.noLocalVersions'
})

onMounted(() => void refresh())
watch(() => jobs.completed[props.kind], () => void refresh())
</script>

<template>
  <div v-if="catalog" class="editor-field">
    <label class="editor-field">{{ label }}
      <select v-model="mode" class="select select-sm" :disabled="disabled">
        <option v-for="item in visibleModes" :key="item.value" :value="item.value">{{ t(item.label, item.params) }}</option>
        <option v-if="missing" :value="mode" disabled>{{ t('game.runtime.missingVersion', { mode }) }}</option>
        <optgroup v-if="options.length" :label="t('game.runtime.localVersions')">
          <option v-for="item in options" :key="item.value" :value="item.value">{{ item.label }}</option>
        </optgroup>
      </select>
    </label>
    <p v-if="!error && message" class="editor-help" role="status">{{ t(message) }}</p>
    <slot />
    <div v-if="bridge && component" class="editor-actions">
      <NuxtLink class="btn btn-xs" :to="{ name: 'settings', query: { section: component.id } }">{{ t(catalog.manager) }}</NuxtLink>
    </div>
  </div>
  <p v-else role="alert">{{ t('game.profile.readFailed') }} {{ kind }}</p>
</template>
