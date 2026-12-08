<script setup lang="ts">
import 'daisyui/components/badge.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable } from '@/features/games/migoto'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'
import MigotoAssetDirectory from './MigotoAssetDirectory.vue'

type ManagedPaths = {
  data: string
  importer: string
  ini: string
  mods?: string
  shaderFixes: string
}

const props = defineProps<{
  mode: MigotoMode
  bridge?: MigotoBridge
  dataDir: string
  importer: MigotoSnapshot['importers'][number]
  paths?: ManagedPaths
  assetFolder?: 'Mod' | 'ModDX12'
  disabled: boolean
}>()

const t = useUiText()
const id = useId()

const visible = computed(() => Boolean(props.paths && isMigotoModeAvailable(props.mode, props.importer)))
const showLocations = computed(() => props.mode === 'dx11' || props.mode === 'wwmi-dx12')
const showAssetDirectory = computed(() => Boolean(props.bridge && props.assetFolder && (props.assetFolder === 'Mod' || props.mode !== 'dx11')))
</script>

<template>
  <section v-if="visible && paths" class="workspace-section directories-section" :aria-labelledby="`${id}-heading`">
    <header class="section-head">
      <div class="section-head__title">
        <AppIcon name="folder" class="section-icon" />
        <h3 :id="`${id}-heading`" class="section-title">{{ t('migoto.workspace.directoriesTitle') }}</h3>
      </div>
      <span v-if="importer.taskId" class="badge badge-sm badge-soft badge-info technical">#{{ importer.taskId }}</span>
    </header>

    <dl v-if="showLocations" class="managed-locations">
      <template v-for="(path, key) in paths" :key="key">
        <div v-if="path && (mode === 'dx11' || key === 'mods' || key === 'shaderFixes')" class="managed-row">
          <dt class="field-caption">{{ t(`migoto.paths.${key}`) }}</dt>
          <dd class="managed-path" dir="ltr">{{ path }}</dd>
        </div>
      </template>
    </dl>

    <MigotoAssetDirectory
      v-if="showAssetDirectory && bridge && assetFolder"
      :key="`${dataDir}:${assetFolder}`"
      class="asset-block"
      :bridge="bridge"
      :data-dir="dataDir"
      :game="importer.gameId"
      :task="importer.taskId"
      :folder="assetFolder"
      :disabled="disabled"
    />
  </section>
</template>

<style scoped>
.directories-section {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.75rem;
  min-inline-size: 0;
  padding: 0.9375rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
}

.section-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  min-inline-size: 0;
}

.section-head__title {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  min-inline-size: 0;
}

.section-icon {
  inline-size: 1rem;
  block-size: 1rem;
  flex-shrink: 0;
  color: var(--appearance-muted);
}

.section-title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
  line-height: 1.35;
}

.managed-locations {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  margin: 0;
  border-block-start: 1px solid var(--appearance-border);
}

.managed-row {
  display: grid;
  grid-template-columns: minmax(9.5rem, 13.5rem) minmax(0, 1fr);
  gap: 0.25rem 0.875rem;
  align-items: baseline;
  min-inline-size: 0;
  padding-block: 0.45rem;
  border-block-end: 1px solid color-mix(in srgb, var(--appearance-border) 68%, transparent);
}

.managed-row:last-child {
  border-block-end: 0;
  padding-block-end: 0;
}

.field-caption {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 550;
  line-height: 1.4;
}

.managed-path {
  margin: 0;
  min-inline-size: 0;
  color: var(--text);
  font-family: ui-monospace, monospace;
  font-size: 0.8125rem;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.asset-block {
  padding: 0.75rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.technical {
  font-family: ui-monospace, monospace;
}

@container (max-width: 34rem) {
  .managed-row {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
