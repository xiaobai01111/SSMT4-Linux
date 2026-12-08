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
useInitialPageLoad(() => available && (loading.value.local || (loading.value.remote && !groups.value.length)))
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
        <!-- 概览压成一行指标：三个计数各占一格，版本库目录跟在同一行，避免占掉大块垂直空间。 -->
        <dl class="overview-stats">
          <div class="overview-stat">
            <dt><AppIcon name="grid" />{{ t('proton.manager.installedVersions') }}</dt>
            <dd>{{ installedCount }}</dd>
          </div>
          <div class="overview-stat">
            <dt><AppIcon name="layers" />{{ t('proton.manager.distribution') }}</dt>
            <dd>{{ groups.length }}</dd>
          </div>
          <div class="overview-stat">
            <dt><AppIcon name="download" />{{ t('proton.manager.activeJobs') }}</dt>
            <dd>{{ jobs.length }}</dd>
          </div>
          <p class="library-path" :title="library.directory">
            <AppIcon name="folder" /><span>{{ t('proton.manager.directory') }}</span><bdi>{{ library.directory }}</bdi>
          </p>
        </dl>
      </section>
      <section v-if="groups.length" class="families" :aria-label="t('proton.manager.distribution')">
        <ProtonFamilyPanel v-for="group in groups" :key="group.id" :group="group" :expanded="expanded === group.id"
          :library-busy="working || changing" :changing="changing" :is-submitted="isSubmitted" :installed="installed"
          :loading="loading" :errors="errors" :import-selection="imported"
          @toggle="chosen = expanded === group.id ? null : group.id" @retry="refresh(true)"
          @install="change('install', $event)" @remove="change('remove', $event)" @forget="forget" />
      </section>
      <p v-else-if="refreshing" class="empty initial-loading-hint" role="status">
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
/* 概览收成一行：三个计数各占一格，版本库目录占剩余宽度。
   原来的三张大卡各带图标和留白，占掉近 150px 却没有更多信息。 */
.overview { min-inline-size: 0; }
.overview-stats {
  display: flex;
  flex-wrap: wrap;
  align-items: stretch;
  gap: 0.5rem;
  margin: 0;
}
.overview-stat {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  padding: 0.625rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--appearance-card);
}
.overview-stat dt {
  display: flex;
  align-items: center;
  gap: 0.375rem;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  white-space: nowrap;
}
.overview-stat dt svg { color: var(--appearance-accent); }
.overview-stat dd {
  margin: 0;
  font-size: 1.125rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.library-path {
  display: flex;
  flex: 1 1 16rem;
  align-items: center;
  gap: 0.5rem;
  min-inline-size: 0;
  padding: 0.625rem 0.875rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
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
  .overview-stat { flex: 1 1 auto; }
}
</style>
