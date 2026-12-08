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

const props = defineProps<{
  hasRemoteBridge: boolean
  remoteLoading: boolean
  actionBusy: boolean
  sites?: RemoteModSites
  provider?: RemoteModProvider
  catalog?: RemoteModPage
  details?: { item: RemoteModItem, details: RemoteModDetails }
  selectedEntry?: GameModSummary
  modsDirectory: string
  updateNexusToken: (token: string | null) => Promise<'read-only' | undefined>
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
const nxm = ref('')
const nexus = computed(() => props.provider === 'nexus' ? props.sites?.nexus : undefined)
const providerName = (provider: RemoteModProvider) => t('mods.remote.sources.' + provider)
const searchLabel = computed(() => t('mods.remote.searchPlaceholder', {
  source: props.provider ? providerName(props.provider) : '',
}))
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
  const provider = props.provider
  if (game && provider) void description.value?.show(game, provider, item)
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

async function saveNexusToken() {
  const draft = token.value
  const value = draft.trim()
  if (!value || props.remoteLoading || props.actionBusy) return
  const result = await props.updateNexusToken(value)
  if (result !== 'read-only' && token.value === draft) token.value = ''
}

function download(file: number) {
  const grant = nxm.value.trim()
  nxm.value = ''
  emit('download', file, nexus.value ? grant || undefined : undefined)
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

watch(() => props.details, details => {
  nxm.value = ''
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
  <div class="remote-mods">
    <section class="group-card" :aria-labelledby="`${id}-title`">
      <header class="panel-head">
      <div class="panel-title">
        <h2 :id="`${id}-title`" class="group-title">{{ t('mods.remote.title') }}</h2>
        <span v-if="catalog" class="badge badge-xs badge-ghost tabular-nums">{{ t('mods.remote.listCount', { count: catalog.items.length }) }}</span>
      </div>
      <div class="panel-actions">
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
      </div>
    </header>

    <form v-if="provider && sites?.providers.length" class="remote-filters" @submit.prevent="search">
      <select
        class="select select-sm filter-select"
        :value="provider"
        :aria-label="t('mods.remote.source')"
        :disabled="remoteLoading || actionBusy"
        @change="switchProvider"
      >
        <option v-for="source in sites?.providers" :key="source" :value="source">{{ providerName(source) }}</option>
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
    </form>

    <div v-if="nexus" class="nexus-band">
      <p class="nexus-help" role="status">{{ t(nexus.configured === null ? 'configSave.unconfirmed'
        : nexus.configured ? 'mods.remote.nexusTokenConfigured' : 'mods.remote.nexusTokenHelp') }}</p>
      <form class="panel-actions" @submit.prevent="saveNexusToken">
        <input
          v-model="token"
          class="input input-sm"
          type="password"
          maxlength="256"
          autocomplete="off"
          :disabled="nexus.configured === null"
          :aria-label="t('mods.remote.nexusToken')"
          :placeholder="t('mods.remote.nexusToken')"
        />
        <button class="btn btn-sm" :disabled="remoteLoading || actionBusy || nexus.configured === null || !token.trim()">{{ t('mods.remote.nexusTokenSave') }}</button>
        <button
          v-if="nexus.configured"
          type="button"
          class="btn btn-sm"
          :disabled="remoteLoading || actionBusy"
          @click="updateNexusToken(null)"
        >
          {{ t('mods.remote.nexusTokenClear') }}
        </button>
        <a
          :href="nexus.accountUrl"
          class="btn btn-sm"
          target="_blank"
          rel="noopener noreferrer"
          @click="openWebsite($event, nexus.accountUrl, 'Nexus Mods')"
        >
          {{ t('mods.remote.nexusAccount') }}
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
      <div class="list-header remote-grid">
        <strong class="list-header__name">{{ providerName(provider) }}</strong>
        <span class="list-header__count tabular-nums">{{ t('mods.remote.listCount', { count: catalog.items.length }) }}</span>
      </div>
      <ul v-if="catalog.items.length" class="list mod-list">
        <li v-for="item in catalog.items" :key="item.id" class="list-row remote-grid remote-row">
          <button
            v-if="item.image && !failedImages.has(item.image.thumbnail)"
            type="button" class="btn btn-ghost btn-square btn-xs remote-row__icon"
            :aria-label="t('mods.remote.previewCover', { name: item.name })"
            @click="previewImage(item)"
          >
            <img
              :key="item.image.thumbnail" :src="item.image.thumbnail" alt="" width="24" height="24"
              loading="lazy" decoding="async" referrerpolicy="no-referrer" @error="failedImages.add(($event.currentTarget as HTMLImageElement).src)"
            />
          </button>
          <span v-else class="remote-row__icon" aria-hidden="true"><AppIcon name="download" /></span>
          <div class="list-col-grow remote-row__body">
            <div class="remote-row__title">
              <strong class="mod-name">{{ item.name }}</strong>
              <span v-if="item.category" class="badge badge-xs badge-ghost">{{ item.category }}</span>
            </div>
            <div v-if="item.author" class="remote-row__meta">{{ item.author }}</div>
          </div>
          <div class="row-actions">
            <button
              type="button"
              class="btn btn-xs"
              :disabled="actionBusy || !selectedEntry?.importer?.taskId || (provider === 'nexus' && !nexus?.configured)"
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

    <nav v-if="provider && sites?.providers.length" class="pagination-bar" :aria-label="providerName(provider)">
      <button type="button" class="btn btn-sm" :disabled="page === 1 || remoteLoading || actionBusy" @click="navigate(page - 1)">
        {{ t('mods.remote.previousPage') }}
      </button>
      <button type="button" class="btn btn-sm" :disabled="!catalog?.more || remoteLoading || actionBusy" @click="navigate(page + 1)">
        {{ t('mods.remote.nextPage') }}
      </button>
    </nav>
    </section>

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
        <div v-if="nexus && details?.details.files.length" class="nxm-grant">
          <p :id="id + '-nxm-help'">{{ t('mods.remote.nexusGrantHelp') }}</p>
          <input
            v-model="nxm"
            class="input input-sm w-full"
            type="password"
            maxlength="2048"
            autocomplete="off"
            :aria-describedby="id + '-nxm-help'"
            :aria-label="t('mods.remote.nexusGrant')"
            :placeholder="t('mods.remote.nexusGrant')"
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
              @click="openWebsite($event, file.url, 'Nexus Mods')"
            >
              {{ t('mods.remote.nexusFreeDownload') }}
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
  </div>
</template>

<style scoped>
/* 与本地列表统一：标题栏、全宽筛选条带、表头与行共用同一组列宽。 */
.remote-mods {
  --remote-cols: 1.5rem minmax(0, 1fr) 15rem;
  display: flex;
  flex: 1;
  flex-direction: column;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
  background: var(--appearance-card);
}

.panel-head,
.panel-title,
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

.panel-head {
  justify-content: space-between;
  padding: 0.875rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
}

.panel-title {
  gap: 0.625rem;
}

.group-title {
  margin: 0;
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  font-weight: 650;
  line-height: 1.4;
}

.nexus-help,
.status-note {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.875rem;
}

.remote-filters {
  padding: 0.75rem var(--group-inset);
  border-block-end: 1px solid var(--appearance-border);
  background: var(--color-base-200);
}

.filter-select {
  background: var(--appearance-card);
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

.nexus-band {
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

/* 表头与行共用同一组网格列，来源名与数量、操作列纵向对齐。 */
.remote-grid {
  display: grid;
  grid-template-columns: var(--remote-cols);
  align-items: center;
  gap: 0.75rem;
  padding: 0.625rem var(--group-inset);
}

.list-header {
  border-block-end: 1px solid var(--appearance-border);
  background: var(--color-base-200);
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--appearance-muted);
}

/* 表头与行共用固定列宽，来源名与数量、操作列纵向对齐。 */
.list-header__count {
  text-align: end;
}

.mod-list {
  margin: 0;
  padding: 0;
}

.remote-row {
  border-block-end: 1px solid color-mix(in srgb, var(--appearance-border) 60%, transparent);
}

.remote-row:last-child {
  border-block-end: 0;
}

.remote-row:hover {
  background: var(--hover);
}

.remote-row__icon {
  display: grid;
  place-items: center;
  inline-size: 24px;
  block-size: 24px;
  padding: 0;
  color: var(--appearance-accent);
}

.remote-row__icon img {
  inline-size: 100%;
  block-size: 100%;
  border-radius: inherit;
  object-fit: cover;
}

.cover-preview {
  display: block;
  width: 100%;
  max-height: 65vh;
  object-fit: contain;
}

.remote-row__icon svg {
  inline-size: 1.125rem;
  block-size: 1.125rem;
}

.remote-row__body {
  display: grid;
  gap: 0.25rem;
  min-inline-size: 0;
}

.row-actions {
  flex-wrap: nowrap;
  justify-content: flex-end;
  gap: 0.125rem;
}

.row-actions svg {
  inline-size: 0.9375rem;
  block-size: 0.9375rem;
  flex: none;
}

.remote-row__title,
.remote-row__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.375rem 0.625rem;
}

.mod-name {
  font-size: 0.9375rem;
  font-weight: 600;
}

.remote-row__meta {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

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
  margin-block-start: auto;
  padding: 0.75rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-200);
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

.nxm-grant {
  display: grid;
  gap: 0.375rem;
  margin-block: 0.625rem;
}

.nxm-grant p {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
}

.technical {
  font-family: ui-monospace, monospace;
}

@container (max-width: 48rem) {
  .remote-mods {
    --remote-cols: 1.5rem minmax(0, 1fr);
  }

  .list-header__count {
    display: none;
  }

  .row-actions {
    grid-column: 1 / -1;
    justify-content: flex-start;
  }
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}
</style>
