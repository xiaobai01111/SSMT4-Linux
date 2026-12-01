<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/select.css'
import ProtonFamilyPanel from '@/components/settings/proton/ProtonFamilyPanel.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { useProtonManager } from '@/composables/settings/useProtonManager'
import { groupProtonVersions } from '@/features/runtime/proton'
import { showMessage } from '@/features/feedback/notifications'
import { versionKindLabel, type ProtonImport, type VersionKind } from '@/desktop/bridge'

const props = withDefaults(defineProps<{ kind?: VersionKind }>(), { kind: 'proton' })
const t = useUiText()
const label = versionKindLabel(props.kind)
const canImport = props.kind === 'proton'
const { available, families, library, jobs, errors, loading, changing, working, refresh, change,
  importInstalled, isSubmitted } = useProtonManager(props.kind)
const groups = computed(() => groupProtonVersions(families.value, library.value?.versions ?? []))
// 家族只决定展示分组；本类别的附件 ID 才决定该版本是否已登记。
const installed = computed(() => new Set(library.value?.versions.filter(item => item.managed).map(item => item.id)))
const installedCount = computed(() => library.value?.versions.length ?? 0)
const refreshing = computed(() => loading.value.remote || loading.value.local)

useFeedbackNotice(() => !available ? {
  type: 'info', title: t('proton.manager.title', { kind: label }), text: t('proton.manager.desktopOnly', { kind: label }),
} : undefined)
for (const [source, title] of [['local', 'proton.manager.installed'], ['remote', 'proton.manager.available']] as const) {
  useFeedbackNotice(() => errors.value[source] ? {
    type: 'error', title: label + ' · ' + t(title), text: t(errors.value[source]),
    action: { label: t('proton.retry'), run: () => refresh(true), disabled: () => refreshing.value || changing.value },
  } : undefined)
}
useFeedbackNotice(() => library.value?.warnings.length ? {
  type: 'warning', title: label + ' · ' + t('proton.manager.libraryWarnings'), text: library.value.warnings.join('\n'),
} : undefined)
// 初次显示第一组；用户主动全部收起时，列表刷新也要保留这个选择。
const chosen = ref<string | null>()
const imported = shallowRef<ProtonImport>()
const expanded = computed(() => chosen.value === null ? null
  : (groups.value.find(group => group.id === chosen.value) ?? groups.value[0])?.id)

async function chooseDirectory() {
  imported.value = undefined
  const result = await importInstalled()
  if (!result) return
  const group = groups.value.find(item => item.local.some(version => version.path === result.path))
  if (group) chosen.value = group.id
  imported.value = result
  showMessage(result.added ? 'success' : 'info', t(result.added ? 'proton.manager.imported' : 'proton.manager.alreadyImported'))
}

function forget(path: string) {
  imported.value = undefined
  void change('forget', path)
}
</script>

<template>
  <SettingsForm class="proton-settings" :title="t('proton.manager.title', { kind: label })"
    :subtitle="t('proton.manager.description', { kind: label })">
    <template #action>
      <div v-if="available" class="toolbar">
        <NuxtLink class="btn btn-ghost" :to="{ name: 'downloads' }"><AppIcon name="download" />{{ t('proton.manager.downloads') }}</NuxtLink>
        <button v-if="canImport" type="button" class="btn" :disabled="changing || working" @click="chooseDirectory">
          <AppIcon name="folder" />{{ t('proton.manager.import') }}
        </button>
        <button type="button" class="btn" :disabled="refreshing || changing" @click="refresh(true)">
          <span v-if="refreshing" class="loading loading-spinner loading-xs" aria-hidden="true" />
          <AppIcon v-else name="refresh" />{{ t(refreshing ? 'proton.loading' : 'proton.manager.refresh') }}
        </button>
      </div>
    </template>
    <template v-if="available">
      <section v-if="library" class="overview" :aria-label="t('proton.manager.overview')">
        <div class="overview-stats">
          <div class="overview-stat">
            <span class="overview-icon"><AppIcon name="grid" /></span>
            <div>
              <div class="overview-label">{{ t('proton.manager.installedVersions') }}</div>
              <div class="overview-value">{{ installedCount }}</div>
            </div>
          </div>
          <div class="overview-stat">
            <span class="overview-icon"><AppIcon name="layers" /></span>
            <div>
              <div class="overview-label">{{ t('proton.manager.distribution') }}</div>
              <div class="overview-value">{{ groups.length }}</div>
            </div>
          </div>
          <div class="overview-stat">
            <span class="overview-icon"><AppIcon name="download" /></span>
            <div>
              <div class="overview-label">{{ t('proton.manager.activeJobs') }}</div>
              <div class="overview-value">{{ jobs.length }}</div>
            </div>
          </div>
        </div>
        <p class="library-path" :title="library.directory">
          <AppIcon name="folder" /><span>{{ t('proton.manager.directory') }}</span><bdi>{{ library.directory }}</bdi>
        </p>
      </section>
      <section v-if="groups.length" class="families" :aria-label="t('proton.manager.distribution')">
        <ProtonFamilyPanel v-for="group in groups" :key="group.id" :group="group" :expanded="expanded === group.id"
          :library-busy="working || changing" :changing="changing" :is-submitted="isSubmitted" :installed="installed"
          :loading="loading" :errors="errors" :import-selection="imported"
          @toggle="chosen = expanded === group.id ? null : group.id" @retry="refresh(true)"
          @install="change('install', $event)" @remove="change('remove', $event)" @forget="forget" />
      </section>
      <p v-else-if="refreshing" class="empty" role="status">
        <span class="loading loading-spinner loading-md" aria-hidden="true" />{{ t('proton.loading') }}
      </p>
      <p v-else-if="!errors.local && !errors.remote" class="empty">{{ t('proton.manager.noVersions', { kind: label }) }}</p>
    </template>
  </SettingsForm>
</template>

<style scoped>
/* 按需载入的 daisyUI 组件继承设置页配色，跟随应用的浅色、深色和系统偏好。 */
.proton-settings {
  --color-base-100: var(--appearance-card);
  --color-base-200: light-dark(#eef0f3, #202327);
  --color-base-300: var(--appearance-border);
  --color-base-content: var(--text);
  --color-neutral: var(--text);
  --color-neutral-content: var(--canvas);
  --color-primary: light-dark(#0864ac, #256ca9);
  --color-primary-content: #fff;
  --color-info: light-dark(#0864ac, #6db3ff);
  --color-info-content: light-dark(#fff, #0d1b2a);
  --color-success: light-dark(#1f7a45, #7fd49f);
  --color-success-content: light-dark(#fff, #0c2216);
  --color-warning: light-dark(#8a5a00, #f0c05a);
  --color-warning-content: light-dark(#fff, #2b1e00);
  --color-error: light-dark(#942e23, #ffb1a7);
  --color-error-content: light-dark(#fff, #301310);
  --border: 1px;
  --radius-box: 0.75rem;
  --radius-field: 0.5rem;
  --radius-selector: 0.25rem;
  --depth: 0;
}
.proton-settings :deep(:is(.btn, .select)) { font-size: 0.9375rem; }
.proton-settings :deep(.btn:enabled) { color: var(--btn-fg); }
.proton-settings :deep(:disabled) { color: var(--appearance-muted); cursor: default; }
.proton-settings :deep(.btn-primary:disabled) {
  background: color-mix(in srgb, var(--color-primary) 35%, var(--appearance-card));
}
.families { display: grid; gap: 0.875rem; min-inline-size: 0; }
.toolbar { display: flex; flex-wrap: wrap; gap: 0.5rem; }
.toolbar .btn { font-weight: 500; }
.overview { display: grid; gap: 0.75rem; min-inline-size: 0; }
.overview-stats { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 0.75rem; }
.overview-stat {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  padding: 1rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}
.overview-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.75rem;
  block-size: 2.75rem;
  border-radius: 0.75rem;
  background: color-mix(in srgb, var(--appearance-accent) 15%, transparent);
  color: var(--appearance-accent);
}
.overview-icon svg { inline-size: 1.375rem; block-size: 1.375rem; }
.overview-label { color: var(--appearance-muted); font-size: 0.875rem; }
.overview-value { font-size: 1.875rem; font-weight: 700; line-height: 1.2; font-variant-numeric: tabular-nums; }
.library-path {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  min-inline-size: 0;
  padding: 0.75rem var(--group-inset);
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.875rem;
}
.library-path span { flex: none; }
.library-path bdi {
  min-inline-size: 0;
  color: var(--text);
  font-size: 0.8125rem;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.empty {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.625rem;
  padding: 2.5rem 1rem;
  border: 1px dashed var(--appearance-border);
  border-radius: var(--radius-box);
  color: var(--appearance-muted);
  font-size: 0.875rem;
}
p { margin: 0; }
svg { inline-size: 1rem; block-size: 1rem; flex: none; }
bdi { font-family: ui-monospace, monospace; }
@container (max-width: 32rem) {
  .overview-stats { grid-template-columns: minmax(0, 1fr); }
}
</style>
