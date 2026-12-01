<script setup lang="ts">
import 'daisyui/components/select.css'
import 'daisyui/components/button.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { GameInstallStatus, GameReleaseChoice } from '@/desktop/bridge'

const props = defineProps<{ gameId: string, options: NonNullable<GameInstallStatus['options']>, pending: boolean }>()
const emit = defineEmits<{ enqueue: [release: GameReleaseChoice] }>()
const t = useUiText()
const fields = [
  { key: 'channel', label: 'game.release.channel', prompt: 'game.release.chooseChannel' },
  { key: 'quality', label: 'game.release.quality', prompt: 'game.release.chooseQuality' },
  { key: 'version', label: 'game.release.version', prompt: 'game.release.chooseVersion' },
] as const
type Field = typeof fields[number]['key']
const selected = reactive<Record<Field, string | null>>({ channel: null, quality: null, version: null })

function values(releases: GameReleaseChoice[], field: Field) {
  return Array.from(new Set(releases.map(row => row[field])))
}

const channelReleases = computed(() => props.options.releases.filter(row => row.channel === selected.channel))
const qualityReleases = computed(() => channelReleases.value.filter(row => row.quality === selected.quality))
const choices = computed(() => ({
  channel: values(props.options.releases, 'channel'),
  quality: values(channelReleases.value, 'quality'),
  version: values(qualityReleases.value, 'version'),
}))
const release = computed(() => qualityReleases.value.find(row => row.version === selected.version))

function reconcileSelection() {
  // 按区服、画质、版本依次清理失效选择，下一级始终使用前一级的新值。
  for (const { key } of fields) {
    const available = choices.value[key]
    const current = selected[key]
    if (current !== null && available.includes(current)) continue
    selected[key] = available.length === 1 ? available[0]! : null
  }
}

// 同一修订的状态刷新保留手动选择；切换游戏或资源包时重新应用配置默认项。
watch([() => props.gameId, () => props.options.revision], () => {
  const preferred = props.options.default
  for (const { key } of fields) selected[key] = preferred?.[key] ?? null
  reconcileSelection()
}, { immediate: true })

function displayName(field: Field, key: string) {
  if (field === 'version') return key
  const names = field === 'channel' ? props.options.names?.channels : props.options.names?.qualities
  const name = names && Object.hasOwn(names, key) ? names[key]?.trim() : undefined
  return name || key || t(field === 'channel' ? 'game.release.defaultChannel' : 'game.release.defaultQuality')
}
</script>

<template>
  <div class="release-fields">
    <label v-for="field in fields" :key="field.key" class="editor-field">
      {{ t(field.label) }}
      <select v-model="selected[field.key]" class="select" :disabled="pending || !choices[field.key].length" @change="reconcileSelection">
        <option v-if="selected[field.key] === null" disabled :value="null">{{ t(field.prompt) }}</option>
        <option v-for="key in choices[field.key]" :key="key" :value="key">{{ displayName(field.key, key) }}</option>
      </select>
    </label>
  </div>
  <div class="picker-actions">
    <button type="button" class="btn btn-sm btn-primary" :disabled="!release || pending" @click="release && emit('enqueue', release)">
      <AppIcon name="download" />{{ t('game.settings.installTab') }}
    </button>
  </div>
</template>

<style scoped>
.release-fields { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 10rem), 1fr)); gap: .75rem; }
.release-fields .select { width: 100%; }
.picker-actions { display: flex; justify-content: flex-start; padding-top: .2rem; }
</style>
