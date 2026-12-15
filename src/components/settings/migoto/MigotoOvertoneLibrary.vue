<script setup lang="ts">
import 'daisyui/components/card.css'
import FilePathText from '@/components/common/FilePathText.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoMode } from '@/features/games/launch'
import { nativeLibraryFolder } from '@/features/mods/libraryModes'
import { showNotification } from '@/features/feedback/notifications'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'

const props = defineProps<{
  mode: MigotoMode
  importer: MigotoSnapshot['importers'][number]
  bridge?: MigotoBridge
  gameRoot?: string
  disabled: boolean
}>()
const t = useUiText()
const heading = useId()
const pending = ref(false)
// 展示用的路径不会回传给桌面。原生库的路径和归属由宿主独立确认。
const folder = computed(() => nativeLibraryFolder(props.mode, props.importer))
const path = computed(() => props.gameRoot && folder.value ? `${props.gameRoot}/${folder.value}` : undefined)
const unavailable = computed(() => !path.value || !props.bridge || props.disabled || pending.value)

async function openFolder() {
  const { bridge, importer: { taskId, gameId } } = props
  if (!bridge || !taskId || unavailable.value) return
  pending.value = true
  try {
    const reply = await bridge.openModAssets(gameId, taskId, props.mode)
    if ('error' in reply) throw reply
  } catch (cause) {
    const message = handledFailure('migoto_read', cause, { notice: gameErrorKey(cause) ?? 'migoto.assets.openFailed', gameId, taskId })
    showNotification('error', t('migoto.overtone.library'), t(message))
  } finally {
    pending.value = false
  }
}

// 页脚与详情共用同一操作，原生库缺失时不能打开普通包目录。
defineExpose({ unavailable, openFolder })
</script>

<template>
  <section class="card library" :aria-labelledby="heading" :aria-busy="pending">
    <div>
      <h4 :id="heading" class="card-title">{{ t('migoto.overtone.library') }}</h4>
      <p class="field-hint">{{ t('migoto.overtone.mods') }}</p>
    </div>
    <FilePathText v-if="path" class="library-path" :path="path" />
    <p v-else class="unavailable">{{ t(folder ? 'migoto.assets.noTask' : 'migoto.overtone.unavailable') }}</p>
    <div class="card-actions">
      <button class="btn btn-sm" type="button" :disabled="unavailable" @click="openFolder">
        <span v-if="pending" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <AppIcon v-else name="folder" />{{ t('migoto.assets.open') }}
      </button>
      <NuxtLink v-if="importer.overtone && importer.taskId" class="btn btn-sm btn-primary"
        :to="{ name: 'mods', query: { game: importer.gameId, tab: 'local' } }">
        <AppIcon name="box" />{{ t('mods.nav.local') }}
      </NuxtLink>
    </div>
  </section>
</template>

<style scoped>
.library { gap: 1rem; }

.card-title {
  margin: 0 0 0.375rem;
  font-size: 1rem;
}

.library-path {
  padding: 0.75rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--chrome);
  font-size: 0.8125rem;
  line-height: 1.6;
}

.unavailable { color: var(--attention); }
.card-actions { justify-content: flex-end; }

@container (max-width: 32rem) {
  .card-actions .btn { flex: 1 0 auto; }
}
</style>
