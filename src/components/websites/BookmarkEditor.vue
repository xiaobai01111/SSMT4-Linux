<script setup lang="ts">
import { BrowserSaveUnprotected } from '@/features/storage/browser'
import { handledFailure } from '@/diagnostics/operations'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import { accessBookmarks, BookmarkRejection, type Bookmark } from '@/features/storage/bookmarks'
import { showNotification } from '@/features/feedback/notifications'

const emit = defineEmits<{ saved: [links: Bookmark[]], closed: [] }>()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const heading = useId()
const validationId = useId()
const previous = shallowRef<Bookmark>()
const name = ref('')
const url = ref('')
const removing = ref(false)
const busy = ref(false)
const validation = shallowRef<BookmarkRejection>()
const title = computed(() => removing.value ? 'websites.editor.remove' : previous.value ? 'websites.editor.edit' : 'websites.editor.add')

useFeedbackNotice(() => validation.value ? {
  type: 'error', title: t(title.value), text: t(validation.value.message), id: validationId, persistent: true,
} : undefined)

async function show(link?: Bookmark) {
  previous.value = link
  name.value = link?.name ?? ''
  url.value = link?.url ?? ''
  removing.value = false
  validation.value = undefined
  // 从删除确认重新进入表单时，等名称输入框挂载后再交给原生对话框分配焦点。
  await nextTick()
  dialog.value?.showModal()
}

async function submit() {
  if (busy.value) return
  busy.value = true
  validation.value = undefined
  try {
    const before = previous.value
    const change = removing.value && before
      ? { previous: before }
      : { previous: before, next: { name: name.value, url: url.value } }
    const links = await accessBookmarks(change)
    emit('saved', links)
    dialog.value?.close()
  } catch (error) {
    if (error instanceof BrowserSaveUnprotected) {
      emit('saved', error.value as Bookmark[])
      dialog.value?.close()
      showNotification('warning', t(title.value), t('dataRecovery.browserSaveUnprotected'))
    } else if (error instanceof DOMException && error.name === 'ConstraintError') validation.value = new BookmarkRejection('websites.validation.duplicate', 'url')
    else if (error instanceof BookmarkRejection) validation.value = error
    else showNotification('error', t(title.value), t(handledFailure('bookmarks_save', error, 'websites.editor.saveFailed')))
  } finally {
    busy.value = false
  }
}

defineExpose({ show })
</script>

<template>
  <dialog ref="dialog" :aria-labelledby="heading" @cancel="busy && $event.preventDefault()" @close="validation = undefined; emit('closed')">
    <form method="dialog" novalidate @submit.prevent="submit">
      <h2 :id="heading">{{ t(title) }}</h2>
      <p v-if="removing">{{ t('websites.editor.confirmDeletePrompt', { name: `\u2068${previous?.name ?? ''}\u2069` }) }}</p>
      <template v-else>
        <label>{{ t('websites.editor.name') }}
          <input v-model="name" class="input" required autofocus autocomplete="off"
            :aria-invalid="validation?.field === 'name'" :aria-describedby="validation?.field === 'name' ? validationId : undefined"
            @input="validation?.field === 'name' && (validation = undefined)" />
        </label>
        <label>{{ t('websites.editor.url') }}
          <input v-model="url" class="input" required type="url" dir="ltr" placeholder="https://example.com" autocomplete="url"
            :aria-invalid="validation?.field === 'url'" :aria-describedby="validation?.field === 'url' ? validationId : undefined"
            @input="validation?.field === 'url' && (validation = undefined)" />
        </label>
      </template>
      <div class="editor-actions">
        <button v-if="previous && !removing" type="button" class="btn btn-ghost editor-remove" :disabled="busy" @click="removing = true; validation = undefined">
          {{ t('websites.editor.remove') }}
        </button>
        <button type="button" class="btn" :disabled="busy" @click="dialog?.close()">{{ t('websites.action.cancel') }}</button>
        <button type="submit" class="btn" :class="removing ? 'btn-error' : 'btn-primary'" :disabled="busy">
          {{ t(removing ? 'websites.editor.confirmDelete' : 'websites.editor.save') }}
        </button>
      </div>
    </form>
  </dialog>
</template>

<style scoped>
dialog {
  inline-size: min(25rem, calc(100% - 2rem)); max-block-size: calc(100dvh - 2rem);
  padding: 1.5rem; border: 1px solid var(--surface-border); border-radius: 0.875rem;
  background: var(--surface); color: var(--text); box-shadow: 0 1rem 4rem #0004;
}
dialog::backdrop { background: #080b1399; }
form, label { display: grid; gap: 1rem; }
h2, p { margin: 0; overflow-wrap: anywhere; }
h2 { font-size: 1.25rem; }
label { gap: 0.375rem; font-size: 0.875rem; font-weight: 600; }
input { inline-size: 100%; padding-inline: 0.75rem; background: var(--canvas); font: inherit; font-weight: 400; }
.editor-actions { display: flex; flex-wrap: wrap; justify-content: flex-end; gap: 0.5rem; margin-block-start: 0.5rem; }
.editor-remove { margin-inline-end: auto; color: var(--color-error); }
</style>
