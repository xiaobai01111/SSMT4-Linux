<script setup lang="ts">
import { loaderFor, type MigotoMode } from '@/features/games/launch'
import { workspaceLayout } from '@/features/mods/model'
import { migotoCapability } from '@/features/games/migoto'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'
import AppIcon from '@/components/icons/AppIcon.vue'
import FilePathText from '@/components/common/FilePathText.vue'
import MigotoAssetDirectory from './MigotoAssetDirectory.vue'

type ManagedPaths = {
  data: string
  importer: string
  ini: string
  game: string
}

const props = defineProps<{
  mode: MigotoMode
  bridge?: MigotoBridge
  dataDir: string
  importer: MigotoSnapshot['importers'][number]
  paths?: ManagedPaths
  disabled: boolean
}>()

const t = useUiText()

const assets = useTemplateRef<InstanceType<typeof MigotoAssetDirectory>>('assets')
defineExpose({
  unavailable: computed(() => assets.value?.unavailable ?? true),
  openFolder: () => assets.value?.openFolder(),
})

const workspace = computed(() => migotoCapability(props.mode, props.importer)?.workspace)
const layout = computed(() => workspace.value && workspaceLayout(workspace.value))
const locations = computed(() => {
  if (!layout.value || !props.paths) return
  const { game, ...runtime } = props.paths
  return {
    ...(loaderFor(props.mode).protocol === 'importer' && runtime),
    mods: props.bridge ? undefined : `${game}/${layout.value.mods}`,
    shaderFixes: `${game}/${layout.value.shaders}`,
  }
})
</script>

<template>
  <section v-if="workspace && layout" class="directories-section" :aria-label="t('migoto.workspace.directoriesTitle')">
    <MigotoAssetDirectory
      ref="assets"
      v-if="bridge"
      :key="`${dataDir}:${importer.gameId}:${importer.taskId}:${workspace}`"
      :bridge="bridge"
      :data-dir="dataDir"
      :game="importer.gameId"
      :task="importer.taskId"
      :workspace="workspace"
      :disabled="disabled"
    />

    <dl v-if="locations" class="managed-locations">
      <template v-for="(path, key) in locations" :key="key">
        <div v-if="path" class="managed-row">
          <dt><AppIcon :name="key === 'ini' ? 'settings' : 'folder'" />{{ t(`migoto.paths.${key}`) }}</dt>
          <dd><FilePathText class="managed-path" :path="path" /></dd>
        </div>
      </template>
    </dl>
  </section>
</template>

<style scoped>
.directories-section {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.75rem;
}

.managed-locations {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  column-gap: 1.5rem;
  margin: 0;
  font-size: 0.8125rem;
}

.managed-row {
  display: grid;
  grid-column: 1 / -1;
  grid-template-columns: subgrid;
  row-gap: 0.35rem;
  align-items: baseline;
  padding: 0.8125rem 0.25rem;
}

.managed-row + .managed-row { border-block-start: 1px solid var(--divider); }
.managed-row:last-child { padding-block-end: 0; }

dt {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  color: var(--appearance-muted);
  font-weight: 550;
}

dt svg { width: 1rem; flex: none; }

dd {
  margin: 0;
  min-width: 0;
}

@container (max-width: 34rem) {
  .managed-locations { grid-template-columns: minmax(0, 1fr); }
  dd { padding-inline-start: 1.5rem; }
}
</style>
