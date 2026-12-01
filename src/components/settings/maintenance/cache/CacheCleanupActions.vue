<script setup lang="ts">
import { storeToRefs } from 'pinia'
import 'daisyui/components/button.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/modal.css'
import { cacheScopeLabel, formatCacheBytes, type CacheCleanupMode } from '@/features/storage/cache'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'

const t = useUiText()
const store = useCacheManagementStore()
const { preview, previewFailure, selected, busy, canPreviewSelected, canPreviewAll, source } = storeToRefs(store)
const dialog = useTemplateRef<HTMLDialogElement>('cleanupDialog')
const mode = ref<CacheCleanupMode>('selected')
const opened = ref(false)

useFeedbackNotice(() => {
  if (!opened.value || busy.value) return
  const title = t('cache.cleanup.confirm')
  if (previewFailure.value) return { type: 'error', title, text: previewFailure.value, persistent: true }
  const result = preview.value
  if (!result) return { type: 'warning', title, text: t('cache.cleanup.previewExpired'), persistent: true }
  if (!result.items) return { type: 'info', title, text: t('cache.cleanup.empty') }
  if (result.retainedItems) return {
    type: 'warning', title, persistent: true,
    text: t('cache.cleanup.retentionWarning', { n: result.retainedItems, size: formatCacheBytes(result.retained) }),
  }
})

function open(scope: CacheCleanupMode) {
  mode.value = scope
  dialog.value?.showModal()
  opened.value = true
  void store.prepareCleanup(scope)
}

function dismiss() {
  store.dismissPreview()
  opened.value = false
  dialog.value?.close()
}

function confirm() {
  if (busy.value || !preview.value?.items) return
  // 先消费最后一份预览，再关闭对话框。确认后的状态由清理面板持续显示。
  void store.confirmCleanup()
  opened.value = false
  dialog.value?.close()
}

onBeforeUnmount(() => store.dismissPreview())
</script>

<template>
  <div class="actions">
    <button type="button" class="btn btn-sm" aria-haspopup="dialog" :disabled="!canPreviewSelected" @click="open('selected')">
      {{ t('cache.cleanup.selected', { n: selected.size }) }}
    </button>
    <button type="button" class="btn btn-sm" aria-haspopup="dialog" :disabled="!canPreviewAll" @click="open('allUnused')">
      {{ t('cache.cleanup.allUnused') }}
    </button>

    <dialog ref="cleanupDialog" class="modal" aria-labelledby="cache-preview-title" aria-describedby="cache-preview-help"
      @cancel.prevent="dismiss">
      <div class="modal-box cache-preview">
        <h3 id="cache-preview-title">
          {{ t(mode === 'selected' ? 'cache.cleanup.confirmSelected' : 'cache.cleanup.confirmAllUnused') }}
        </h3>
        <p id="cache-preview-help" class="muted">
          {{ t('cache.cleanup.scope', { scope: t(cacheScopeLabel(source)) }) }}
          {{ t(mode === 'selected' ? 'cache.cleanup.selectedHelp' : 'cache.cleanup.allUnusedHelp') }}
        </p>
        <p v-if="busy" role="status" class="preview-loading">
          <span class="loading loading-spinner loading-sm" aria-hidden="true" />{{ t('cache.cleanup.previewing') }}
        </p>
        <template v-else-if="preview">
          <dl class="preview-stats">
            <div><dt>{{ t('cache.cleanup.projects') }}</dt><dd>{{ preview.projects }}</dd></div>
            <div><dt>{{ t('cache.cleanup.items') }}</dt><dd>{{ preview.items }}</dd></div>
            <div><dt>{{ t('cache.cleanup.files') }}</dt><dd>{{ preview.files }}</dd></div>
            <div><dt>{{ t('cache.cleanup.estimated') }}</dt><dd>{{ formatCacheBytes(preview.estimated) }}</dd></div>
          </dl>
          <p class="muted">{{ t('cache.summary.estimateHelp') }}</p>
        </template>
        <form class="modal-action" @submit.prevent="confirm">
          <button type="button" class="btn btn-sm" autofocus @click="dismiss">{{ t('cache.cancel') }}</button>
          <button type="submit" class="btn btn-sm btn-primary" :disabled="busy || !preview?.items">{{ t('cache.cleanup.confirm') }}</button>
        </form>
      </div>
    </dialog>
  </div>
</template>

<style scoped>
.actions { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; }
.cache-preview { display: grid; gap: 0.75rem; max-inline-size: min(32rem, calc(100vw - 2rem));
  background: var(--appearance-card); border: 1px solid var(--appearance-border); }
.cache-preview h3 { margin: 0; font-size: 1.15rem; }
.muted { color: var(--appearance-muted); font-size: 0.8125rem; }
.preview-loading { display: flex; align-items: center; gap: 0.5rem; }
.preview-stats { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.625rem; margin: 0; }
.preview-stats dt { color: var(--appearance-muted); font-size: 0.8125rem; }
.preview-stats dd { margin-inline-start: 0; font-weight: 600; font-variant-numeric: tabular-nums; }
.modal-action { margin: 0.25rem 0 0; flex-wrap: wrap; }
</style>
