<script setup lang="ts">
import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import 'daisyui/components/button.css'
import 'daisyui/components/input.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import BookmarkEditor from '@/components/websites/BookmarkEditor.vue'
import ContentBackdrop from '@/components/layout/ContentBackdrop.vue'
import WebLinkCard from '@/components/websites/WebLinkCard.vue'
import { accessBookmarks, type Bookmark } from '@/features/storage/bookmarks'

const t = useUiText()
const catalog = computed(() => [
  { title: 'websites.catalog.projects', sites: [
    { name: 'SSMT4-Linux', detail: t('websites.catalog.sourceDetail'), url: 'https://github.com/xiaobai01111/SSMT4-Linux', icon: 'home' },
    { name: t('websites.catalog.releases'), detail: t('websites.catalog.releasesDetail'), url: 'https://github.com/xiaobai01111/SSMT4-Linux/releases', icon: 'download' },
    { name: t('websites.catalog.resourceRepo'), detail: t('websites.catalog.resourceRepoDetail'), url: 'https://github.com/xiaobai01111/SSMT4-Linux-resource', icon: 'folder' },
  ] },
  { title: 'websites.catalog.linuxGaming', sites: [
    { name: 'ProtonDB', detail: t('websites.catalog.protonDbDetail'), url: 'https://www.protondb.com/', icon: 'monitor' },
    { name: 'GE-Proton', detail: t('websites.catalog.geProtonDetail'), url: 'https://github.com/GloriousEggroll/proton-ge-custom', icon: 'layers' },
    { name: 'DXVK', detail: t('websites.catalog.dxvkDetail'), url: 'https://github.com/doitsujin/dxvk', icon: 'grid' },
  ] },
] as const)

const editor = useTemplateRef<InstanceType<typeof BookmarkEditor>>('editor')
const bookmarks = shallowRef<Bookmark[]>([])
const query = ref('')
const term = computed(() => query.value.trim().toLowerCase())
const loaded = ref(false)
useInitialPageLoad(() => !loaded.value)
const readFailed = ref('')
useHead(() => ({ title: t('websites.title') }))

function matches(...fields: string[]) {
  return fields.some(field => field.toLowerCase().includes(term.value))
}
const groups = computed(() => catalog.value.map(group => ({
  title: group.title,
  sites: group.sites.filter(site => matches(site.name, site.detail, site.url)),
})).filter(group => group.sites.length))
const personal = computed(() => bookmarks.value.filter(link => matches(link.name, link.url)))

useFeedbackNotice(() => readFailed.value ? {
  type: 'error', title: t('websites.personal'), text: t(readFailed.value), windowScope: true,
  action: { label: t('websites.action.retry'), run: refresh },
} : undefined)
useFeedbackNotice(() => term.value && loaded.value && !readFailed.value && !personal.value.length && !groups.value.length ? {
  type: 'info', title: t('websites.title'), text: t('websites.search.noResults'), windowScope: true,
  action: { label: t('websites.search.clear'), run: () => { query.value = '' } },
} : undefined)

// 再次聚焦时读取其他窗口的结果。更早发起的读取不能覆盖较新的提交回执。
let revision = 0
async function refresh() {
  const request = ++revision
  try {
    const links = await accessBookmarks()
    if (request !== revision) return
    bookmarks.value = links
    readFailed.value = ''
    pollRecovered('bookmarks_read')
  } catch (cause) {
    if (request === revision) readFailed.value = handledFailure('bookmarks_read', cause,
      { notice: 'websites.readFailed', polling: true })
  } finally {
    if (request === revision) loaded.value = true
  }
}
function saved(links: Bookmark[]) {
  revision++
  bookmarks.value = links
  readFailed.value = ''
  pollRecovered('bookmarks_read')
  query.value = ''
}
onMounted(() => { void refresh(); window.addEventListener('focus', refresh) })
onBeforeUnmount(() => window.removeEventListener('focus', refresh))
</script>

<template>
  <div class="websites">
    <header class="directory-header">
      <ContentBackdrop class="directory-art" />
      <h1>{{ t('websites.title') }}</h1>
      <div class="directory-tools">
        <label class="input directory-search">
          <AppIcon name="search" />
          <input v-model="query" type="search" :aria-label="t('websites.search.placeholder')" :placeholder="t('websites.search.placeholder')" />
        </label>
        <button type="button" class="btn btn-primary" @click="editor?.show()"><AppIcon name="plus" />{{ t('websites.editor.add') }}</button>
      </div>
    </header>

    <section v-if="!term || personal.length || readFailed" aria-labelledby="personal-heading">
      <h2 id="personal-heading">{{ t('websites.personal') }}</h2>
      <ul v-if="personal.length" class="site-grid">
        <WebLinkCard v-for="link in personal" :key="link.id" :name="link.name" :url="link.url" :detail="link.url" icon="link" editable
          @edit="editor?.show(link)" />
      </ul>
      <p v-else-if="!readFailed" class="directory-empty">{{ t(loaded ? 'websites.empty' : 'websites.loading') }}</p>
    </section>

    <section v-for="group in groups" :key="group.title" class="catalog-group" :aria-label="t(group.title)">
      <h2>{{ t(group.title) }}</h2>
      <ul class="site-grid">
        <WebLinkCard v-for="site in group.sites" :key="site.url" :name="site.name" :detail="site.detail"
          :icon="site.icon" :url="site.url" />
      </ul>
    </section>
    <BookmarkEditor ref="editor" @saved="saved" @closed="refresh" />
  </div>
</template>

<style scoped>
.websites {
  --color-base-100: var(--surface); --color-base-200: var(--sidebar); --color-base-300: var(--surface-border);
  --color-base-content: var(--text); --color-primary: var(--focus); --color-primary-content: var(--canvas);
  --color-error: light-dark(#ac302e, #ffaaa5); --color-error-content: var(--canvas);
  --border: 1px; --depth: 0; --radius-field: 0.5rem;
  inline-size: min(100%, 72rem); min-inline-size: 0; margin-inline: auto;
  padding: clamp(1rem, 3vw, 2.5rem) clamp(1rem, 3.5vw, 3rem) 2rem;
}
.directory-header {
  position: relative; isolation: isolate; overflow: hidden;
  padding: clamp(1rem, 2.5vw, 2rem); border: 1px solid var(--surface-border); border-radius: 1rem;
  background: var(--surface);
}
.directory-art { inset-inline-start: 36%; z-index: -2; --wallpaper-position: 70% 32%; }
.directory-header::before {
  position: absolute; z-index: -1; inset: 0; content: '';
  background: linear-gradient(90deg, var(--surface) 35%, color-mix(in srgb, var(--surface) 92%, transparent) 49%, transparent 85%);
}
h1, h2, p { margin: 0; }
h1 { font-size: clamp(1.6rem, 3vw, 2.125rem); line-height: 1.25; }
h2 { margin-block-end: 0.7rem; font-size: 1.0625rem; }
section { margin-block-start: 1.5rem; }
.directory-tools { display: flex; flex-wrap: wrap; align-items: center; gap: 0.625rem; margin-block-start: 1rem; }
.directory-search { inline-size: min(19rem, 100%); min-inline-size: 0; background: var(--color-base-100); }
.directory-search input { min-inline-size: 0; font: inherit; }
.directory-tools svg { flex: none; inline-size: 1rem; block-size: 1rem; }
.site-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 16rem), 1fr)); gap: 0.625rem; margin: 0; padding: 0; list-style: none; }
.catalog-group { --site-accent: light-dark(#31658b, #8dc9ed); }
.catalog-group + .catalog-group { --site-accent: light-dark(#326b5b, #91d4bb); }
.directory-empty { padding: 0.875rem 1rem; border: 1px dashed var(--surface-border); border-radius: 0.75rem; color: var(--muted); font-size: 0.875rem; }
.websites :deep(.btn) { color: var(--btn-fg); }
.websites :deep(.btn:focus-visible), .websites :deep(.input:focus-within) { outline: 2px solid var(--focus); outline-offset: 2px; }
</style>
