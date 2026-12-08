<script setup lang="ts">
import 'daisyui/components/fieldset.css'
import 'daisyui/components/radio.css'
import type { MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable, migotoImporterLabel } from '@/features/games/migoto'
import type { MigotoSnapshot } from '@/features/mods/migoto'

const props = defineProps<{ importer: MigotoSnapshot['importers'][number], disabled?: boolean, fixed?: boolean, selectedHints?: boolean, inspectDeployments?: boolean }>()
const mode = defineModel<MigotoMode>({ required: true })
const id = useId()
const t = useUiText()
const canSelect = (option: MigotoMode) => isMigotoModeAvailable(option, props.importer)
  || (props.inspectDeployments && option !== 'dx11' && props.importer.dx12Deployments?.includes(option))
const modes = computed(() => {
  const { importer } = props
  const options: MigotoMode[] = ['dx11', 'dx12']
  if (canSelect('zzmidx12') || mode.value === 'zzmidx12') options.push('zzmidx12')
  if (canSelect('wwmi-dx12') || (props.selectedHints && mode.value === 'wwmi-dx12')) options.push('wwmi-dx12')
  return options
})
const unavailable = computed(() => {
  const { importer } = props
  if (mode.value === 'wwmi-dx12' && !importer.wwmiDx12) return t('migoto.mode.wwmiDx12Unavailable')
  if (importer.dx12Status) return t('migoto.mode.wwmiDx12Registered', { version: importer.dx12Status.version })
  if (mode.value === 'zzmidx12' && !isMigotoModeAvailable(mode.value, importer)) return t('migoto.mode.zzmidx12Unavailable')
  if (!importer.dx12 && (!importer.wwmiDx12 || mode.value === 'dx12')) return t('migoto.mode.dx12Unavailable')
})
const showOriginalHint = computed(() => props.importer.wwmiDx12 && (!props.selectedHints || mode.value === 'wwmi-dx12'))
</script>

<template>
  <fieldset class="fieldset text-sm" :disabled="disabled"
    :aria-describedby="[unavailable && `${id}-unavailable`, showOriginalHint && `${id}-original`].filter(Boolean).join(' ') || undefined">
    <legend class="fieldset-legend">{{ t('migoto.mode.title') }}</legend>
    <p v-if="fixed">{{ migotoImporterLabel('dx11', importer) }}</p>
    <template v-else>
      <label v-for="option in modes" :key="option" class="flex items-center gap-2">
        <input v-model="mode" class="radio radio-sm" type="radio" :name="id" :value="option" :disabled="!canSelect(option)" />
        <span>{{ migotoImporterLabel(option, importer) }}</span>
      </label>
    </template>
    <p v-if="unavailable" :id="`${id}-unavailable`">
      <template v-if="fixed && importer.dx12Status">{{ migotoImporterLabel('dx12', importer) }} — </template>{{ unavailable }}
    </p>
    <p v-if="showOriginalHint" :id="`${id}-original`">{{ t(importer.wwmiDx12?.reshade ? 'migoto.mode.wwmiDx12ManagedHint' : 'migoto.mode.wwmiDx12Hint') }}</p>
  </fieldset>
</template>
