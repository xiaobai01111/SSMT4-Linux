<script setup lang="ts">
import 'daisyui/components/fieldset.css'
import 'daisyui/components/radio.css'
import { loaderFor, loaderIds, loaderPolicy, type MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable, migotoDeployed, migotoImporterLabel, migotoModeStatus } from '@/features/games/migoto'
import type { MigotoSnapshot } from '@/features/mods/migoto'

const props = defineProps<{
  importer: MigotoSnapshot['importers'][number]
  choices?: readonly MigotoMode[]
  disabled?: boolean
  fixed?: boolean
  selectedHints?: boolean
  inspectDeployments?: boolean
}>()
const mode = defineModel<MigotoMode>({ required: true })
const id = useId()
const t = useUiText()
const canSelect = (option: MigotoMode) => isMigotoModeAvailable(option, props.importer)
  || (props.inspectDeployments && migotoDeployed(option, props.importer))
function available(protocol: string) {
  return props.importer.capabilities?.find(item => loaderFor(item.mode).protocol === protocol)?.mode
}

const modes = computed(() => {
  // 设置内列出所有已声明能力及仍可撤销的旧部署，浏览版本不影响选择范围。
  if (props.choices) return props.choices
  const { importer } = props
  const options = new Set<MigotoMode>()
  const primary = available('importer')
  if (primary) options.add(primary)
  const alternate = available('native') ?? available('proxy') ?? loaderIds.find(key => loaderFor(key).protocol === 'proxy')
  if (alternate) options.add(alternate)
  for (const item of importer.capabilities ?? []) options.add(item.mode)
  if (props.inspectDeployments) {
    if (importer.deploymentMode) options.add(importer.deploymentMode)
    for (const deployed of importer.dx12Deployments ?? []) options.add(deployed)
  }
  if (props.selectedHints || loaderFor(mode.value).protocol !== 'addon') options.add(mode.value)
  return [...options]
})

const status = computed(() => !props.choices ? migotoModeStatus(mode.value, props.importer) : undefined)
const unavailable = computed(() => {
  const { importer } = props
  const selected = loaderFor(mode.value)
  if (props.choices && (selected.protocol === 'importer' || isMigotoModeAvailable(mode.value, importer))) return
  if (status.value) return t(status.value.hint, { version: status.value.version ?? '' })
  if (!isMigotoModeAvailable(mode.value, importer) && selected.protocol !== 'importer' && selected.protocol !== 'proxy') {
    return t(loaderPolicy.unavailable[selected.protocol])
  }
  if (!available('proxy') && (selected.protocol === 'proxy' || !importer.capabilities?.some(item => loaderFor(item.mode).protocol !== 'importer'))) {
    return t(loaderPolicy.unavailable.proxy)
  }
})

const hints = computed(() => {
  const displayed: { key: string, text: string }[] = []
  for (const capability of props.importer.capabilities ?? []) {
    if (props.selectedHints && capability.mode !== mode.value) continue
    const { protocol } = loaderFor(capability.mode)
    const presentation = loaderPolicy.modeHints[protocol]
    if (!presentation || displayed.some(entry => entry.key === protocol)) continue
    const managed = presentation.role && capability.dependencies.some(item => item.role === presentation.role && item.source)
    displayed.push({ key: protocol, text: managed && presentation.managedHint ? presentation.managedHint : presentation.hint })
  }
  return displayed
})
</script>

<template>
  <fieldset class="fieldset text-sm" :disabled="disabled"
    :aria-describedby="[unavailable && `${id}-unavailable`, ...hints.map(item => `${id}-${item.key}`)].filter(Boolean).join(' ') || undefined">
    <legend class="fieldset-legend">{{ t('migoto.mode.title') }}</legend>
    <p v-if="fixed || choices?.length === 1">{{ migotoImporterLabel(mode, importer) }}</p>
    <template v-else>
      <label v-for="option in modes" :key="option" class="flex items-center gap-2">
        <input v-model="mode" class="radio radio-sm" type="radio" :name="id" :value="option" :disabled="!canSelect(option)" />
        <span>{{ migotoImporterLabel(option, importer) }}</span>
      </label>
    </template>
    <p v-if="unavailable" :id="`${id}-unavailable`">
      <template v-if="fixed && status">{{ status.label }} — </template>{{ unavailable }}
    </p>
    <p v-for="item in hints" :id="`${id}-${item.key}`" :key="item.key">{{ t(item.text) }}</p>
  </fieldset>
</template>
