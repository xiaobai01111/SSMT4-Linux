<script setup lang="ts">
import type { AdapterInfo } from '@/desktop/bridge'

const { gpu } = defineProps<{ gpu: AdapterInfo }>()
const t = useUiText()
const tones = { integrated: 'badge-info', discrete: 'badge-success', virtual: 'badge-warning', cpu: 'badge-warning', other: 'badge-ghost', unknown: 'badge-ghost' } as const
const kinds = { integrated: 'settings.system.gpuIntegrated', discrete: 'settings.system.gpuDiscrete', virtual: 'settings.system.gpuVirtual', cpu: 'settings.system.gpuSoftware', other: 'settings.system.gpuOther', unknown: 'settings.system.gpuUnknown' }

// pci.ids 的“芯片 [产品名]”只调整显示层级，未识别的格式保留完整名称。
const product = computed(() => /^([\w-]+) \[([^\]]+)\]$/.exec(gpu.name))
const drivers = computed(() => ([
  ['settings.system.kernelDriver', gpu.kernelDriver],
  ['settings.system.driverVersion', gpu.kernelVersion],
  ['settings.system.driverProvider', gpu.provider],
  ['settings.system.userspaceDriver', [gpu.driver, gpu.driverVersion].filter(Boolean).join(' · ')],
  ['settings.system.vulkanApi', gpu.api],
] as const).filter(([, value]) => value))
</script>

<template>
  <article class="adapter">
    <header>
      <h4><bdi>{{ product?.[2] ?? gpu.name }}</bdi></h4>
      <small v-if="gpu.pci" class="badge badge-ghost">PCI <bdi>{{ gpu.pci }}</bdi></small>
    </header>
    <p class="kind">
      <span class="badge badge-soft" :class="tones[gpu.kind] ?? 'badge-ghost'">{{ t(kinds[gpu.kind] ?? kinds.unknown) }}</span>
      <bdi v-if="product">{{ product[1] }}</bdi>
    </p>
    <dl v-if="drivers.length">
      <div v-for="[label, value] in drivers" :key="label"><dt>{{ t(label) }}</dt><dd><bdi>{{ value }}</bdi></dd></div>
    </dl>
    <p v-else class="missing">{{ t('settings.system.noDriverDetails') }}</p>
  </article>
</template>

<style scoped>
.adapter { padding: clamp(1rem, 2cqi, 1.4rem); }
header { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 0.5rem 1rem; }
h4, dd, .kind { margin: 0; }
h4 { font-size: clamp(1.12rem, 1.55cqi, 1.25rem); font-weight: 600; }
small, dt, .kind, .missing { font-size: 0.875rem; color: var(--appearance-muted); }
header .badge { block-size: 1.625rem; font-family: ui-monospace, monospace; }
.kind { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; margin-block-start: 0.5rem; }
.kind .badge { block-size: 1.5rem; font-size: 0.8125rem; }
dl { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 9rem), 1fr)); gap: 0.875rem 1.25rem; margin: 1rem 0 0; padding-block-start: 1rem; border-block-start: 1px solid var(--divider); }
dd { margin-block-start: 0.25rem; font-weight: 500; }
</style>
