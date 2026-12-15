<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import OvertoneCover from './OvertoneCover.vue'
import type { useOvertoneLibrary } from '@/composables/mods/useOvertoneLibrary'
import type { OvertoneMod } from '@/features/mods/migoto'

import ModPanelHeader from './ModPanelHeader.vue'
import ModFilters from './ModFilters.vue'
import ModImportActions from './ModImportActions.vue'
import ModLayoutSwitch from './ModLayoutSwitch.vue'
import ModItemActions from './ModItemActions.vue'
import type { LocalModFilter } from '@/features/mods/model'

const layout = defineModel<'grid' | 'list'>('layout', { required: true })
const props = defineProps<{ library: ReturnType<typeof useOvertoneLibrary>, installed: boolean, gameId: string, manager: string, defaultFilter: LocalModFilter }>()
const status = ref<LocalModFilter>(props.defaultFilter)
watch(() => props.defaultFilter, next => { status.value = next })
const { view, busy, error, change, open, cover, refresh } = props.library
const t = useUiText()
const id = useId()
const search = ref('')
const character = ref('')
const preset = ref('')
const name = ref('')
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const image = ref('')
const previewFailed = ref(false)
const request = shallowRef<{ kind: 'remove' | 'preview', entry: OvertoneMod } | { kind: 'delete', name: string }>()
const characters = computed(() => [...new Set(view.value?.entries.map(item => item.object).filter(Boolean))].sort())
const matching = computed(() => {
  const query = search.value.trim().toLowerCase()
  return view.value?.entries.filter(item => (!character.value || item.object === character.value)
    && [item.name, item.object, item.relativePath].some(field => field.toLowerCase().includes(query))) ?? []
})

const filtered = computed(() => matching.value.filter(item => status.value === 'all' || item.enabled === (status.value === 'enabled')))

watch(view, (state, previous) => {
  if (state?.revision === previous?.revision) return
  // 新搭配或原生目录变更后，不能继续确认上一个快照的删除动作。
  dialog.value?.close()
  request.value = undefined
  preset.value = state?.current ?? ''
  if (!characters.value.includes(character.value)) character.value = ''
}, { immediate: true })

async function save() {
  if (await change({ kind: 'save', name: name.value.trim() })) name.value = ''
}

async function show(action: NonNullable<typeof request.value>, thumbnail = '') {
  request.value = action
  image.value = thumbnail
  previewFailed.value = false
  dialog.value?.showModal()
  // 复用已经加载的封面，未载入时点击仍可直接读取。
  if (action.kind !== 'preview' || thumbnail) return
  try {
    const src = await cover(action.entry.id)
    if (request.value !== action) return
    if (src) image.value = src
    else previewFailed.value = true
  } catch {
    if (request.value === action) previewFailed.value = true
  }
}

function confirm() {
  const action = request.value
  dialog.value?.close()
  if (action?.kind === 'delete') void change(action)
  if (action?.kind === 'remove') void change({ kind: 'remove', id: action.entry.id })
}
</script>

<template>
  <section class="overtone-panel" :aria-label="t('migoto.overtone.library')" :aria-busy="busy">
    <ModPanelHeader>
      <button v-if="view" class="btn btn-sm presets" type="button" :popovertarget="id + '-loadouts'">
        <AppIcon name="layers" /><span>{{ view.current || t('mods.overtone.loadout') }}</span><AppIcon name="chevron" />
      </button>
      <NuxtLink class="btn btn-sm btn-square configure" :to="{ name: 'settings', query: { section: manager, game: gameId, panel: 'advanced' } }"
        :aria-label="t('mods.overtone.settings')" :title="t('mods.overtone.settings')"><AppIcon name="settings" /></NuxtLink>
      <ModImportActions :can-open="installed && !busy" :can-import="Boolean(view) && !busy" @open="open"
        @folder="change({ kind: 'import' })" @archive="change({ kind: 'import-archive' })" />
    </ModPanelHeader>
    <div v-if="view" :id="id + '-loadouts'" class="loadouts" popover>
      <div class="preset-picker">
        <label :for="id + '-preset'"><AppIcon name="layers" />{{ t('mods.overtone.loadout') }}</label>
        <select :id="id + '-preset'" v-model="preset" class="select select-sm" :disabled="busy || !view.presets.length">
          <option value="">{{ t('mods.overtone.custom') }}</option>
          <option v-for="item in view.presets" :key="item" :value="item">{{ item }}</option>
        </select>
        <button class="btn btn-sm" type="button" :disabled="busy || !preset" @click="change({ kind: 'apply', name: preset })">
          {{ t('mods.overtone.apply') }}
        </button>
        <button class="btn btn-sm btn-ghost danger" type="button" :disabled="busy || !preset" aria-haspopup="dialog"
          @click="show({ kind: 'delete', name: preset })">{{ t('mods.overtone.delete') }}</button>
      </div>
      <form @submit.prevent="save">
        <input v-model="name" class="input input-sm" maxlength="64" :aria-label="t('mods.overtone.new')" :placeholder="t('mods.overtone.new')" />
        <button class="btn btn-sm" type="submit" :disabled="busy || !name.trim() || view.presets.includes(name.trim())">
          {{ t('mods.overtone.save') }}
        </button>
      </form>
    </div>

    <p v-if="!installed" class="message">{{ t('migoto.assets.noTask') }}</p>
    <div v-else-if="error" class="message" role="alert">
      <span>{{ error }}</span>
      <button class="btn btn-sm" type="button" :disabled="busy" @click="refresh">{{ t('mods.actions.refresh') }}</button>
    </div>
    <template v-else-if="view">
      <div class="toolbar">
        <ModFilters v-model="status" :entries="matching" />
        <label class="input input-sm toolbar-search">
          <AppIcon name="search" />
          <input v-model="search" type="search" :aria-label="t('mods.overtone.search')" :placeholder="t('mods.overtone.search')" />
        </label>
        <select v-model="character" class="select select-sm category-filter" :aria-label="t('mods.overtone.filter')">
          <option value="">{{ t('mods.overtone.filter') }}</option>
          <option v-for="item in characters" :key="item" :value="item">{{ item }}</option>
        </select>
        <ModLayoutSwitch v-model="layout" />
      </div>

      <p v-if="!filtered.length" class="message" role="status">
        {{ t(view.entries.length ? 'mods.overtone.noMatches' : 'mods.overtone.empty') }}
      </p>
      <ul v-else class="mod-list" :data-layout="layout">
        <li v-for="item in filtered" :key="item.id" class="mod-row">
          <OvertoneCover :key="view.revision" class="artwork" :entry="item" :load="cover" @preview="show({ kind: 'preview', entry: item }, $event)" />
          <div class="identity">
            <strong class="mod-name" :title="item.name">{{ item.name }}</strong>
            <p class="mod-meta" :title="item.relativePath">{{ item.object || t('mods.overtone.unassigned') }}</p>
            <code class="mod-path" dir="ltr" :title="item.relativePath">{{ item.relativePath }}</code>
          </div>
          <ModItemActions :name="item.name" :enabled="item.enabled" :disabled="busy"
            @toggle="change({ kind: 'toggle', id: item.id, enabled: !item.enabled })">
            <button type="button" class="btn btn-sm danger" :disabled="busy || item.enabled" aria-haspopup="dialog"
              :title="item.enabled ? t('mods.overtone.removeHint') : undefined" @click="show({ kind: 'remove', entry: item })">
              {{ t('mods.overtone.remove') }}
            </button>
          </ModItemActions>
        </li>
      </ul>
      <p class="hint">{{ t('mods.overtone.filtered', { count: filtered.length, total: view.entries.length }) }}</p>
    </template>
    <p v-else class="message" role="status">{{ t('game.common.loading') }}</p>
    <p class="hint">{{ t('mods.overtone.hint') }}</p>

    <dialog ref="dialog" class="modal" :aria-labelledby="id + '-dialog'" @close="request = undefined">
      <div v-if="request" class="modal-box" :class="{ preview: request.kind === 'preview' }">
        <h3 :id="id + '-dialog'">{{ request.kind === 'delete' ? request.name : request.entry.name }}</h3>
        <template v-if="request.kind === 'preview'">
          <img v-if="image && !previewFailed" :src="image" :alt="request.entry.name" @error="previewFailed = true" />
          <p v-else role="status">{{ t(previewFailed ? 'mods.overtone.coverFailed' : 'game.common.loading') }}</p>
        </template>
        <template v-else>
          <p v-if="request.kind === 'remove'" class="technical" dir="ltr">{{ request.entry.relativePath }}</p>
          <p>{{ t(request.kind === 'remove' ? 'mods.overtone.confirmRemove' : 'mods.overtone.confirmDelete') }}</p>
        </template>
        <div class="modal-action">
          <button class="btn btn-sm" type="button" @click="dialog?.close()">{{ t(request.kind === 'preview' ? 'game.common.close' : 'game.common.cancel') }}</button>
          <button v-if="request.kind !== 'preview'" class="btn btn-sm btn-error" type="button" :disabled="busy" @click="confirm">{{ t('mods.local.confirm') }}</button>
        </div>
      </div>
    </dialog>
  </section>
</template>

<style scoped src="./ModLibrary.css"></style>
<style scoped>
.overtone-panel { font-size: .875rem; }
.presets span { max-width: 10rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.loadouts {
  inset: auto;
  position-area: bottom center;
  position-try-fallbacks: flip-block;
  width: min(28rem, 90vw);
  margin: .4rem 0;
  padding: 1rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  color: var(--text);
  background: var(--surface);
  box-shadow: 0 1rem 2rem #0003;
}
.preset-picker, .loadouts form, .message { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem; }
.loadouts form { margin-top: .8rem; }
.preset-picker label { display: flex; width: 100%; align-items: center; gap: .5rem; font-weight: 600; }
.preset-picker svg { width: 1rem; color: var(--appearance-accent); }
.loadouts :is(input, select) { min-width: 0; flex: 1 1 9rem; }

.technical, .hint { font-size: .8125rem; color: var(--appearance-muted); overflow-wrap: anywhere; }
.danger:enabled:hover { background: var(--color-error); color: var(--color-error-content); }
.hint, .message { margin: 0; padding: 0.75rem var(--group-inset); line-height: 1.55; overflow-wrap: anywhere; }
.hint { border-block-start: 1px solid var(--appearance-border); }
.message { justify-content: center; min-block-size: 6rem; color: var(--appearance-muted); }
.modal-box { background: var(--appearance-card); color: var(--text); }
.modal-box h3 { font-size: 1.0625rem; margin: 0 0 1rem; }
.preview { inline-size: min(90vw, 56rem); max-inline-size: none; }
.preview img { display: block; margin: auto; max-inline-size: 100%; max-block-size: 60vh; object-fit: contain; }
</style>
