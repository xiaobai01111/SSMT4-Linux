<script setup lang="ts">
import { diagnosticText } from '@/diagnostics/operations'
import { formatBytes } from '@/features/downloads/jobs'
import { localOptions, releaseAction, protonReleaseDate, type ProtonGroup } from '@/features/runtime/proton'
import type { ProtonImport, ProtonLibrary } from '@/desktop/bridge'
import 'daisyui/components/modal.css'

const props = defineProps<{
  group: ProtonGroup
  expanded: boolean
  libraryBusy: boolean
  changing: boolean
  canInstall: boolean
  canRemove: boolean
  canForget: boolean
  releaseActions: ProtonLibrary['releaseActions']
  isSubmitted: (releaseId: string) => boolean
  loading: { local: boolean, remote: boolean }
  errors: { local: string, remote: string }
  importSelection?: ProtonImport
}>()
const emit = defineEmits<{ toggle: [], install: [id: string], remove: [id: string], forget: [path: string], retry: [] }>()
const t = useUiText()
const localPicker = useId()
const remotePicker = useId()
const localSelect = useTemplateRef<HTMLSelectElement>('localSelect')
const localPath = ref('')
const releaseId = ref('')
const removeDialog = useTemplateRef<HTMLDialogElement>('removeDialog')
const removeTitle = useId()
// 两个 Steam 库可能含有同名工具，本地选择使用扫描返回的真实路径。
const local = computed(() => props.group.local.find(item => item.path === localPath.value))
const releases = computed(() => [...(props.group.remote?.versions ?? [])].sort((a, b) => b.published.localeCompare(a.published)))
const release = computed(() => releases.value.find(item => item.id === releaseId.value))
const title = computed<string>(() => props.group.name || t('proton.family.otherLocal'))
const initial = computed(() => Array.from(title.value.trim())[0]?.toUpperCase() ?? '?')
const options = computed(() => localOptions(props.group.local, t))
const localBusy = computed(() => props.libraryBusy || props.loading.local || !!props.errors.local)
const removeDisabled = computed(() => localBusy.value || local.value?.canRemove !== true)
// 组件只读取宿主签发的附件操作和当前界面状态。其余附件的下载不影响本次选择。
const action = (id: string) => releaseAction(props.group.remote, id, props.releaseActions)
const installDisabled = computed(() => props.changing || props.isSubmitted(releaseId.value) || props.loading.local || props.loading.remote
  || !!props.errors.local || !!props.errors.remote || !release.value || action(release.value.id) !== 'install')

useFeedbackNotice(() => props.expanded && props.group.remote?.error ? {
  type: 'error', title: `${title.value} · ${t('proton.family.sourceUnavailable')}`, text: diagnosticText(props.group.remote, t),
  windowScope: true,
  action: {
    label: t('proton.retry'), run: () => emit('retry'),
    disabled: () => props.loading.remote || props.loading.local || props.changing,
  },
} : undefined)
function installLabel(id: string) {
  if (action(id) === 'installed') return 'proton.family.installed'
  return props.isSubmitted(id) ? 'proton.family.queued' : 'proton.family.download'
}

watch(() => props.importSelection, result => {
  if (!result || !props.group.local.some(item => item.path === result.path)) return
  localPath.value = result.path
  // 展开动画期间浏览器会跳过隐藏的控件；等待面板可见再定位到选中的版本。
  requestAnimationFrame(async () => {
    const animations = localSelect.value?.closest('details')?.getAnimations({ subtree: true }) ?? []
    await Promise.allSettled(animations.map(animation => animation.finished))
    if (props.expanded && props.importSelection === result) localSelect.value?.focus()
  })
}, { immediate: true, flush: 'post' })

// 刷新删除了选项时回到占位项；折叠面板、切换本地目录都要取消待确认的卸载。
watch(release, item => { if (!item) releaseId.value = '' })
watch([local, () => props.expanded], ([item]) => {
  if (!item) localPath.value = ''
  removeDialog.value?.close()
})

function remove() {
  if (removeDisabled.value || !local.value) return
  removeDialog.value?.close()
  emit('remove', local.value.id)
}
</script>

<template>
  <details class="collapse collapse-arrow" :open="expanded">
    <summary class="collapse-title" @click.prevent="emit('toggle')">
      <span class="family-mark" aria-hidden="true">{{ initial }}</span>
      <span class="family-name">
        <strong>{{ title }}</strong>
        <span v-if="group.id" class="family-id">{{ group.id }}</span>
      </span>
      <span class="summary-counts">
        <span class="badge" :class="group.local.length ? 'badge-soft badge-success' : 'badge-ghost'">
          {{ t('proton.family.localCount', { n: group.local.length }) }}
        </span>
        <span v-if="group.remote" class="badge badge-soft badge-info">
          {{ t('proton.family.remoteCount', { n: releases.length }) }}
        </span>
      </span>
    </summary>

    <div class="collapse-content">
      <div class="version-columns" :class="{ 'remote-only': !group.local.length && group.remote }">
        <div class="version-field" :class="{ 'field-empty': !group.local.length }" :aria-busy="loading.local">
          <div class="field-head">
            <label :for="localPicker">{{ t('proton.manager.installed') }}</label>
            <span class="badge badge-ghost">{{ group.local.length }}</span>
          </div>
          <div class="version-actions">
            <select :id="localPicker" ref="localSelect" v-model="localPath" class="select" :disabled="!group.local.length">
              <option value="" disabled>{{ t('proton.family.chooseLocal') }}</option>
              <option v-for="item in options" :key="item.path" :value="item.path">
                {{ item.label }}
              </option>
            </select>
            <button v-if="canRemove && local?.managed" class="btn" type="button" aria-haspopup="dialog" :disabled="removeDisabled"
              @click="removeDialog?.showModal()">{{ t('proton.family.remove') }}</button>
            <button v-if="canForget && local?.imported" class="btn" type="button" :disabled="localBusy"
              @click="emit('forget', local.path)">{{ t('proton.family.forget') }}</button>
          </div>
          <p v-if="local" class="path-line">
            <span v-if="local.imported" class="badge badge-soft badge-info badge-sm">{{ t('proton.family.imported') }}</span>
            <bdi>{{ local.path }}</bdi>
          </p>
          <p v-else-if="!group.local.length && !errors.local">{{ t(loading.local ? 'proton.loading' : 'proton.family.noLocal') }}</p>
          <dialog ref="removeDialog" class="modal" :aria-labelledby="removeTitle">
            <div class="modal-box">
              <h3 :id="removeTitle">{{ t('proton.family.removeQuestion') }}</h3>
              <form method="dialog" class="modal-action">
                <button class="btn" autofocus>{{ t('proton.cancel') }}</button>
                <button class="btn btn-error" type="button" :disabled="removeDisabled" @click="remove">{{ t('proton.family.confirmRemove') }}</button>
              </form>
            </div>
          </dialog>
        </div>

        <div v-if="group.remote" class="version-field" :aria-busy="loading.remote">
          <div class="field-head">
            <label :for="remotePicker">{{ t(group.remote.installable ? 'proton.manager.available' : 'proton.family.sourceReleases') }}</label>
            <span class="badge badge-ghost">{{ releases.length }}</span>
          </div>
          <div class="version-actions">
            <select :id="remotePicker" v-model="releaseId" class="select" :disabled="!releases.length">
              <option value="" disabled>{{ t('proton.family.chooseRemote') }}</option>
              <option v-for="item in releases" :key="item.id" :value="item.id">
                {{ item.version }}{{ item.prerelease ? ' · ' + t('proton.family.prerelease') : '' }} · {{ protonReleaseDate(item.published) || t('proton.family.unknownDate') }}{{ action(item.id) === 'installed' ? ' · ' + t('proton.family.installed') : '' }}
              </option>
            </select>
            <button v-if="canInstall" class="btn btn-primary" type="button" :disabled="installDisabled"
              @click="release && emit('install', release.id)">
              {{ t(installLabel(releaseId)) }}
            </button>
          </div>
          <p v-if="!group.remote.installable">{{ t('proton.family.sourceOnly') }}</p>
          <p v-if="!group.remote.error && release" class="meta">
            <span v-if="release.arch" class="badge badge-ghost">{{ release.arch }}</span>
            <span v-if="release.size" class="badge badge-ghost">{{ formatBytes(release.size) }}</span>
            <span class="badge badge-ghost">
              <template v-if="protonReleaseDate(release.published)"><time :datetime="release.published">{{ t('proton.family.released', { date: protonReleaseDate(release.published) }) }}</time></template>
              <template v-else>{{ t('proton.family.unknownDate') }}</template>
            </span>
          </p>
          <p v-else-if="!group.remote.error && !releases.length && !errors.remote">{{ t(loading.remote ? 'proton.loading' : 'proton.family.noRemote') }}</p>
          <p v-if="group.remote.fetchedAt" class="fetched">{{ t('proton.family.fetchedAt', { date: new Date(group.remote.fetchedAt * 1000).toLocaleString() }) }}</p>
        </div>
      </div>
    </div>
  </details>
</template>

<style scoped>
.collapse {
  border: 1px solid var(--appearance-border);
  background: var(--appearance-card);
  transition: border-color 0.15s, box-shadow 0.15s;
}
.collapse:hover { border-color: color-mix(in srgb, var(--appearance-accent) 40%, var(--appearance-border)); }
.collapse[open] {
  border-color: color-mix(in srgb, var(--appearance-accent) 55%, var(--appearance-border));
  box-shadow: inset 0.1875rem 0 0 var(--appearance-accent), 0 0.25rem 1.25rem color-mix(in srgb, var(--appearance-accent) 10%, transparent);
}
.collapse-title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem 0.875rem;
  min-block-size: 4rem;
  padding: 0.75rem 3rem 0.75rem var(--group-inset);
}
.collapse-title:hover { background: var(--hover); }
.family-mark {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.375rem;
  block-size: 2.375rem;
  border-radius: 0.625rem;
  background: color-mix(in srgb, var(--appearance-accent) 16%, transparent);
  color: var(--appearance-accent);
  font-size: 1.0625rem;
  font-weight: 700;
}
.family-name { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.125rem 0.625rem; min-inline-size: 0; }
.family-name strong { font-size: 1.0625rem; font-weight: 650; line-height: 1.4; overflow-wrap: anywhere; }
.family-id { color: var(--appearance-muted); font: 0.8125rem ui-monospace, monospace; }
.summary-counts { display: flex; gap: 0.5rem; margin-inline-start: auto; }
.badge { block-size: 1.625rem; padding-inline: 0.625rem; font-size: 0.8125rem; font-weight: 500; white-space: nowrap; }
.badge b { font-weight: 700; font-variant-numeric: tabular-nums; }
.badge-ghost { color: var(--appearance-muted); }
.collapse-content { padding: 0 var(--group-inset) var(--group-inset); }
.version-columns {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.875rem;
  padding-block-start: 1rem;
  border-block-start: 1px solid var(--appearance-border);
}
.version-field {
  display: grid;
  align-content: start;
  gap: 0.75rem;
  min-inline-size: 0;
  padding: 1rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--color-base-200);
}
.version-field:only-child { grid-column: 1 / -1; }
/* 本地没有版本时，不让空栏占掉一半宽度：远程版本列表独占整行，
   163 个版本的下拉框与下载按钮才有足够空间。 */
.remote-only { grid-template-columns: minmax(0, 1fr); }
.field-empty {
  padding: 0.625rem 0.875rem;
  border-style: dashed;
  background: transparent;
}
.field-empty .field-head { gap: 0.5rem; }
.field-empty p { font-size: 0.8125rem; }
.field-head { display: flex; align-items: center; justify-content: space-between; gap: 0.5rem; }
label { font-size: 0.9375rem; font-weight: 650; }
.version-actions { display: flex; flex-wrap: wrap; gap: 0.5rem; align-items: center; }
.select { flex: 1 1 11rem; min-inline-size: 0; inline-size: 100%; background: var(--color-base-100); }
p { margin: 0; font-size: 0.875rem; line-height: 1.6; overflow-wrap: anywhere; }
p { color: var(--appearance-muted); }
.meta { display: flex; flex-wrap: wrap; gap: 0.375rem; }
.fetched { font-size: 0.8125rem; }
.modal-box { background: var(--surface); color: var(--text); }
.modal-box h3 { margin: 0; font-size: 1.0625rem; }
.path-line { display: flex; flex-wrap: wrap; align-items: center; gap: 0.25rem 0.5rem; }
.path-line bdi { color: var(--text); font-size: 0.8125rem; }
bdi { font-family: ui-monospace, monospace; }
@media (prefers-reduced-motion: reduce) {
  .collapse { transition: none; }
  .collapse[open] > .collapse-title::after { transform: translateY(-50%) rotate(225deg); }
}
@container (max-width: 40rem) {
  .version-columns { grid-template-columns: minmax(0, 1fr); }
  .summary-counts { margin-inline-start: 3.25rem; }
}
</style>
