<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/modal.css'

const props = defineProps<{ directory: string, failure: string }>()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const opened = ref(false)
onMounted(() => {
  dialog.value?.showModal()
  opened.value = true
})
useFeedbackNotice(() => opened.value && props.failure ? {
  type: 'error', title: t('resource.missing.title'), text: t(props.failure), persistent: true,
} : undefined)
</script>

<template>
  <dialog ref="dialog" class="modal" aria-labelledby="resource-loss-title" aria-describedby="resource-loss-help" @close="opened = false">
    <div class="modal-box">
      <h2 id="resource-loss-title">{{ t('resource.missing.title') }}</h2>
      <div id="resource-loss-help">
        <template v-if="directory">
          <p>{{ t('resource.missing.restoreLocation') }}</p>
          <code><bdi>{{ directory }}</bdi></code>
        </template>
        <p>{{ t('resource.missing.settingsHint') }}</p>
        <p>{{ t('resource.missing.downloadHint') }}</p>
      </div>
      <form method="dialog" class="modal-action">
        <button class="btn btn-sm" autofocus>{{ t('resource.missing.later') }}</button>
        <NuxtLink class="btn btn-sm btn-primary" :to="{ name: 'settings', query: { section: 'resource-check' } }" @click="dialog?.close()">{{ t('resource.missing.openSettings') }}</NuxtLink>
      </form>
    </div>
  </dialog>
</template>

<style scoped>
.modal {
  --color-base-100: var(--surface); --color-base-200: var(--sidebar); --color-base-300: var(--surface-border);
  --color-base-content: var(--text); --color-primary: var(--focus); --color-primary-content: var(--surface);
  --radius-box: 0.875rem; --radius-field: 0.5rem; --size-field: 0.25rem; --border: 1px; --depth: 0;
  color: var(--text);
}
.modal-box { box-sizing: border-box; max-width: 30rem; border: 1px solid var(--surface-border); }
h2 { margin: 0; font-size: 1.25rem; }
p { color: var(--muted); }
code { display: block; padding: 0.625rem; border-radius: 0.375rem; background: var(--sidebar); overflow-wrap: anywhere; }
.modal-action { flex-wrap: wrap; }
a { text-decoration: none; }
</style>
