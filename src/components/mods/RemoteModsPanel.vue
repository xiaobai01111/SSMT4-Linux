<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import 'daisyui/components/list.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import RemoteModDescriptionDialog from '@/components/mods/RemoteModDescriptionDialog.vue'
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import type { GameModSummary, RemoteModDetails, RemoteModItem, RemoteModPage, RemoteModProvider, RemoteModSites } from '@/features/mods/model'
import { formatBytes } from '@/features/downloads/jobs'

import ModPanelHeader from './ModPanelHeader.vue'
import ModLayoutSwitch from './ModLayoutSwitch.vue'

const layout = defineModel<'grid' | 'list'>('layout', { required: true })
const props = defineProps<{
  nativeLibrary: boolean
  issue?: string
  hasRemoteBridge: boolean
  remoteLoading: boolean
  actionBusy: boolean
  sites?: RemoteModSites
  provider?: RemoteModProvider
  catalog?: RemoteModPage
  details?: { item: RemoteModItem, details: RemoteModDetails }
  selectedEntry?: GameModSummary
  modsDirectory: string
  updateCredential: (provider: RemoteModProvider, token: string | null) => Promise<'read-only' | undefined>
}>()
const emit = defineEmits<{
  refresh: [query: string, page: number, provider?: RemoteModProvider]
  inspect: [item: RemoteModItem]
  download: [file: number, grant?: string]
  closeDetails: []
}>()

const t = useUiText()
const id = useId()
const query = ref('')
const submittedQuery = ref('')
const page = ref(1)
const token = ref('')
const grant = ref('')
const source = computed(() => props.sites?.providers.find(candidate => candidate.id === props.provider))
const account = computed(() => source.value?.account)
const sourceParameters = computed(() => ({ source: source.value?.name ?? '' }))
const grantParameters = computed(() => ({ scheme: source.value?.grantScheme ?? '' }))
const searchLabel = computed(() => t('mods.remote.searchPlaceholder', sourceParameters.value))
const dialog = useTemplateRef<HTMLDialogElement>('files')
const canBrowse = computed(() => props.hasRemoteBridge && Boolean(props.selectedEntry))
const viewer = useTemplateRef<HTMLDialogElement>('viewer')
const artwork = shallowRef<RemoteModItem>()
const failedImages = reactive(new Set<string>())
const previewSrc = computed(() => {
  const image = artwork.value?.image
  return image?.preview && !failedImages.has(image.preview) ? image.preview : image?.thumbnail
})

const description = useTemplateRef<InstanceType<typeof RemoteModDescriptionDialog>>('description')

function openDescription(item: RemoteModItem) {
  const game = props.selectedEntry?.game.id
  if (game && source.value) void description.value?.show(game, source.value, item)
}

// 条目属于当前游戏、来源和目录页；切换上下文后不保留已打开的详情。
watch([() => props.catalog, () => props.provider, () => props.selectedEntry?.game.id], () => description.value?.close())

function previewImage(item: RemoteModItem) {
  artwork.value = item
  viewer.value?.showModal()
}

function previewFailed(src: string) {
  failedImages.add(src)
  if (src === artwork.value?.image?.thumbnail) viewer.value?.close()
}

// 翻页或切换游戏后只记住新列表的图片状态，不沿用同编号条目的预览。
watch(() => props.catalog, () => {
  if (viewer.value?.open) viewer.value.close()
  failedImages.clear()
})

function search() {
  submittedQuery.value = query.value.trim()
  page.value = 1
  emit('refresh', submittedQuery.value, 1)
}

function switchProvider(event: Event) {
  const source = (event.target as HTMLSelectElement).value as RemoteModProvider
  page.value = 1
  submittedQuery.value = query.value.trim()
  token.value = ''
  emit('refresh', submittedQuery.value, 1, source)
}

async function saveCredential() {
  const draft = token.value
  const value = draft.trim()
  if (!props.provider || !value || props.remoteLoading || props.actionBusy) return
  const result = await props.updateCredential(props.provider, value)
  if (result !== 'read-only' && token.value === draft) token.value = ''
}

function download(file: number) {
  if (props.nativeLibrary || props.issue) return
  const permit = grant.value.trim()
  grant.value = ''
  emit('download', file, source.value?.grantScheme ? permit || undefined : undefined)
}

function navigate(next: number) {
  page.value = next
  emit('refresh', submittedQuery.value, next)
}

watch(() => props.selectedEntry?.game.id, () => {
  query.value = ''
  token.value = ''
  search()
}, { immediate: true })

watch(() => props.nativeLibrary ? undefined : props.details, details => {
  grant.value = ''
  // 附件回执回来后才展示选择对话框，不用目录卡片猜测默认附件。
  if (details && !dialog.value?.open) dialog.value?.showModal()
  if (!details && dialog.value?.open) dialog.value.close()
}, { flush: 'post' })

async function openWebsite(event: MouseEvent, url: string, name: string) {
  const desktop = window.ssmt4Desktop
  if (!desktop) return
  event.preventDefault()
  try {
    const reply = await desktop.openWebLink(url)
    if (reply === true) return
    if (reply !== false) throw reply
    showNotification('error', name, t('mods.remote.openSiteFailed'))
  } catch (cause) {
    showNotification('error', name, t(handledFailure('browser_open', cause, 'mods.remote.openSiteFailed')))
  }
}
</script>

<template>
  <section class="remote-mods" :aria-label="t('mods.remote.title')">

    <ModPanelHeader>
      <a
        v-for="(url, name) in sites?.websites"
        :key="name"
        :href="url"
        target="_blank"
        rel="noopener noreferrer"
        class="btn btn-sm"
        @click="openWebsite($event, url, String(name))"
        @auxclick.middle="openWebsite($event, url, String(name))"
      >
        <AppIcon name="external" />{{ name }}
      </a>
      <button type="button" class="btn btn-sm" :disabled="!canBrowse || remoteLoading || actionBusy" @click="search">
        <AppIcon name="refresh" />{{ t('mods.actions.refresh') }}
      </button>
    </ModPanelHeader>
    <div v-if="nativeLibrary" class="alert alert-soft alert-info" role="status">
      <span>{{ t('mods.workspace.nativeDownload') }}</span>
    </div>
    <div v-else-if="issue" class="alert alert-soft alert-info" role="status">
      <span>{{ t(issue) }}</span>
      <NuxtLink class="btn btn-sm" :to="{ name: 'settings', query: { section: 'mod-management', game: selectedEntry?.game.id } }">
        {{ t('mods.settings.openMigotoManager') }}
      </NuxtLink>
    </div>

    <form v-if="provider && sites?.providers.length" class="remote-filters" @submit.prevent="search">
      <select
        class="select select-sm filter-select"
        :value="provider"
        :aria-label="t('mods.remote.source')"
        :disabled="remoteLoading || actionBusy"
        @change="switchProvider"
      >
        <option v-for="option in sites?.providers" :key="option.id" :value="option.id">{{ option.name }}</option>
      </select>
      <label class="input input-sm filter-search">
        <AppIcon name="search" />
        <input
          v-model="query"
          type="search"
          maxlength="80"
          :aria-label="searchLabel"
          :placeholder="searchLabel"
        />
      </label>
      <button class="btn btn-sm" :disabled="remoteLoading || actionBusy">{{ t('mods.remote.search') }}</button>
      <ModLayoutSwitch v-model="layout" />
    </form>

    <div v-if="account && source" class="account-band">
      <p class="account-help" role="status">{{ t(account.configured === null ? 'configSave.unconfirmed'
        : account.configured ? 'mods.remote.credentialConfigured' : 'mods.remote.credentialHelp', sourceParameters) }}</p>
      <form class="panel-actions" @submit.prevent="saveCredential">
        <input
          v-model="token"
          class="input input-sm"
          type="password"
          maxlength="256"
          autocomplete="off"
          :disabled="account.configured === null"
          :aria-label="t('mods.remote.credential', sourceParameters)"
          :placeholder="t('mods.remote.credential', sourceParameters)"
        />
        <button class="btn btn-sm" :disabled="remoteLoading || actionBusy || account.configured === null || !token.trim()">{{ t('mods.remote.credentialSave') }}</button>
        <button
          v-if="account.configured"
          type="button"
          class="btn btn-sm"
          :disabled="remoteLoading || actionBusy"
          @click="updateCredential(source.id, null)"
        >
          {{ t('mods.remote.credentialClear') }}
        </button>
        <a
          :href="account.url"
          class="btn btn-sm"
          target="_blank"
          rel="noopener noreferrer"
          @click="openWebsite($event, account.url, source.name)"
        >
          {{ t('mods.remote.account', sourceParameters) }}
        </a>
      </form>
    </div>

    <div v-if="remoteLoading || !hasRemoteBridge || (sites && (!sites.available || !provider))" class="status-band">
      <p v-if="remoteLoading" role="status" class="status-note">{{ t('mods.remote.loading') }}</p>
      <p v-else-if="!hasRemoteBridge" role="status" class="alert alert-soft alert-info">{{ t('mods.desktopOnly') }}</p>
      <p v-else-if="sites && !sites.available" role="status" class="status-note">{{ t('mods.remote.syncResources') }}</p>
      <p v-else-if="sites && !provider" role="status" class="status-note">{{ t('mods.remote.noCatalog') }}</p>
    </div>

    <template v-if="catalog && provider">
      <div class="list-header">
        <strong class="list-header__name">{{ source?.name }}</strong>
        <span class="list-header__count tabular-nums">{{ t('mods.remote.listCount', { count: catalog.items.length }) }}</span>
        <small v-if="!nativeLibrary && modsDirectory" :title="modsDirectory">{{ t('mods.remote.ruleKeepDisabled') }}</small>
      </div>
      <ul v-if="catalog.items.length" class="mod-list" :data-layout="layout">
        <li v-for="item in catalog.items" :key="item.id" class="mod-row remote-row">
          <button
            v-if="item.image && !failedImages.has(item.image.thumbnail)"
            type="button" class="artwork remote-row__icon"
            :aria-label="t('mods.remote.previewCover', { name: item.name })"
            @click="previewImage(item)"
          >
            <img
              :key="item.image.thumbnail" :src="item.image.thumbnail" alt="" width="24" height="24"
              loading="lazy" decoding="async" referrerpolicy="no-referrer" @error="failedImages.add(($event.currentTarget as HTMLImageElement).src)"
            />
          </button>
          <span v-else class="artwork remote-row__icon" aria-hidden="true"><AppIcon name="download" /></span>
          <div class="identity remote-row__body">
            <div class="remote-row__title">
              <strong class="mod-name" :title="item.name">{{ item.name }}</strong>
              <span v-if="item.category" class="badge badge-xs badge-ghost">{{ item.category }}</span>
            </div>
            <div v-if="item.author" class="mod-meta remote-row__meta">{{ item.author }}</div>
          </div>
          <div class="row-actions">
            <button
              type="button"
              class="btn btn-xs"
              :disabled="nativeLibrary || !!issue || actionBusy || !selectedEntry?.importer?.taskId || (account != null && !account.configured)"
              @click="emit('inspect', item)"
            >
              <AppIcon name="download" />{{ t('mods.remote.chooseFile') }}
            </button>
            <button type="button" class="btn btn-xs" aria-haspopup="dialog" @click="openDescription(item)">
              {{ t('mods.remote.viewDescription') }}
            </button>
          </div>
        </li>
      </ul>
      <div v-else class="empty-state"><p>{{ t('mods.remote.noResults') }}</p></div>
    </template>

    <nav v-if="provider && sites?.providers.length" class="pagination-bar" :aria-label="source?.name">
      <button type="button" class="btn btn-sm" :disabled="page === 1 || remoteLoading || actionBusy" @click="navigate(page - 1)">
        {{ t('mods.remote.previousPage') }}
      </button>
      <button type="button" class="btn btn-sm" :disabled="!catalog?.more || remoteLoading || actionBusy" @click="navigate(page + 1)">
        {{ t('mods.remote.nextPage') }}
      </button>
    </nav>

    <dialog
      ref="files"
      class="modal"
      :aria-labelledby="`${id}-files-title`"
      @close="emit('closeDetails')"
      @cancel="actionBusy && $event.preventDefault()"
    >
      <div class="modal-box">
        <h3 :id="`${id}-files-title`" class="modal-title">{{ details?.details.name }}</h3>
        <p>{{ t('mods.remote.ruleKeepDisabled') }}</p>
        <p v-if="details && modsDirectory" class="target-inline">
          {{ t('mods.remote.targetDir') }}: <code class="technical" dir="ltr">{{ modsDirectory }}</code>
        </p>
        <p v-if="actionBusy" role="status">{{ t('mods.remote.submitting') }}</p>
        <div v-if="source?.grantScheme && details?.details.files.length" class="download-grant">
          <p :id="id + '-grant-help'">{{ t('mods.remote.grantHelp', grantParameters) }}</p>
          <input
            v-model="grant"
            class="input input-sm w-full"
            type="password"
            maxlength="2048"
            autocomplete="off"
            :aria-describedby="id + '-grant-help'"
            :aria-label="t('mods.remote.grant', grantParameters)"
            :placeholder="t('mods.remote.grant', grantParameters)"
          />
        </div>
        <p v-if="!details?.details.files.length">{{ t('mods.remote.noFiles') }}</p>
        <ul v-else class="list">
          <li v-for="file in details.details.files" :key="file.id" class="list-row">
            <div class="list-col-grow"><strong>{{ file.name }}</strong> · {{ formatBytes(file.size) }}</div>
            <a
              v-if="file.url"
              :href="file.url"
              class="btn btn-xs"
              target="_blank"
              rel="noopener noreferrer"
              @click="openWebsite($event, file.url, source?.name ?? '')"
            >
              {{ t('mods.remote.authorizeDownload') }}
            </a>
            <button type="button" class="btn btn-xs btn-primary" :disabled="actionBusy" @click="download(file.id)">
              {{ t('mods.remote.actionDownload') }}
            </button>
          </li>
        </ul>
        <form method="dialog" class="modal-action">
          <button class="btn btn-sm" :disabled="actionBusy">{{ t('game.common.cancel') }}</button>
        </form>
      </div>
    </dialog>
    <dialog
      ref="viewer" class="modal" :aria-labelledby="`${id}-cover`"
      @close="!viewer?.open && (artwork = undefined)"
    >
      <div class="modal-box">
        <h3 :id="`${id}-cover`" class="modal-title">{{ artwork?.name }}</h3>
        <img
          v-if="artwork && previewSrc" :key="previewSrc" class="cover-preview" :src="previewSrc" :alt="artwork.name"
          referrerpolicy="no-referrer" @error="previewFailed(($event.currentTarget as HTMLImageElement).src)"
        />
        <form method="dialog" class="modal-action">
          <button class="btn btn-sm">{{ t('game.common.close') }}</button>
        </form>
      </div>
    </dialog>
    <RemoteModDescriptionDialog ref="description" @open-site="openWebsite" />
  </section>
</template>

<style scoped src="./ModLibrary.css"></style>
<style scoped>
.panel-actions,
.remote-filters,
.target-inline,
.row-actions,
.pagination-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.account-help,
.status-note {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.remote-filters { margin-bottom: 1rem; }
.remote-filters :is(.btn, .input, .select) { min-height: 2.25rem; font-size: .86rem; }
.alert { margin-bottom: 1rem; }
.filter-select {
  background-color: var(--appearance-card);
  width: 13rem;
}

.filter-search {
  flex: 1 1 14rem;
  min-inline-size: 0;
  background: var(--appearance-card);
}

.filter-search input {
  min-inline-size: 0;
}

.filter-search svg,
.panel-actions svg,
.row-actions svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.account-band {
  display: grid;
  gap: 0.5rem;
  padding: 0.75rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

.status-band {
  padding: 0.75rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

.target-inline {
  color: var(--appearance-muted);
  min-inline-size: 0;
}

.target-inline code {
  overflow-wrap: anywhere;
  color: var(--text);
}

.list-header small { margin-inline-start: auto; font-size: .78rem; }
.list-header { display: flex; flex-wrap: wrap; align-items: center; gap: 1rem; font-size: .85rem; margin-bottom: .8rem; color: var(--appearance-muted); }
button.artwork { cursor: zoom-in; }
.remote-row .btn { min-height: 1.9rem; font-size: .8rem; }
.remote-row .badge { max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
[data-layout=grid] .remote-row { grid-template-columns: minmax(0, 1fr); }
[data-layout=grid] .identity { margin-inline: .9rem; }
[data-layout=grid] .row-actions { margin-inline: .9rem; }
[data-layout=grid] .row-actions button { flex: auto; }
.remote-row__title { display: flex; align-items: center; gap: .4rem; }
.cover-preview { display: block; width: 100%; max-height: 65vh; object-fit: contain; }
.empty-state {
  display: grid;
  flex: 1;
  align-content: center;
  justify-items: center;
  padding: clamp(1.5rem, 4vw, 2.5rem) var(--group-inset);
  text-align: center;
}

.empty-state p {
  margin: 0;
  max-inline-size: 40rem;
  color: var(--appearance-muted);
  font-size: 0.875rem;
  line-height: 1.55;
}

.pagination-bar {
  margin-block-start: 1.2rem;
  justify-content: center;
  padding: 0.75rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);

}

.modal-box {
  background: var(--appearance-card);
  color: var(--text);
}

.modal-title {
  margin: 0 0 0.5rem;
  font-size: 1.0625rem;
  font-weight: 650;
}

.download-grant {
  display: grid;
  gap: 0.375rem;
  margin-block: 0.625rem;
}

.download-grant p {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.technical {
  font-family: ui-monospace, monospace;
}

@container (max-width: 39rem) {
  [data-layout=list] .row-actions { grid-column: 1 / -1; display: flex; justify-content: end; }
  [data-layout=list] .remote-row { grid-template-columns: auto minmax(0, 1fr); }
}
</style>
