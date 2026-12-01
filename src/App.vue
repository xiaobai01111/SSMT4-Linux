<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import AppNav from '@/components/layout/AppNav.vue'
import { useOnboarding } from '@/composables/useOnboarding'
import ResourceLossNotice from '@/components/settings/maintenance/ResourceLossNotice.vue'
import { resourceErrorKey, useMissingResourceDirectory } from '@/composables/settings/useMissingResourceDirectory'
import { usePreferencesStore } from '@/stores/preferences'
import { showNotification } from '@/features/feedback/notifications'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

// 静态桌面和已完成引导的档案不需要下载向导及八个步骤的依赖。
const OnboardingWizard = defineAsyncComponent(() => import('@/components/onboarding/OnboardingWizard.vue'))
const SettingsView = defineAsyncComponent(() => import('@/views/SettingsView.vue'))

const preferences = usePreferencesStore()
const recovery = useState<boolean>('metadata-recovery', () => false)
const { ready, snapshot, failure, preview, saving, completionError, canComplete, complete } = useOnboarding(recovery)
const t = useUiText()
const versionJobs = useVersionJobsStore()
const titlebarHeight = computed(() => preferences.appearance.titlebarHeight)
const { directory: missingDirectory, observe, failure: startupFailure } = useMissingResourceDirectory()

async function checkStartupVersion(check: NonNullable<Window['ssmt4Desktop']>['versionCheck']) {
  const title = t('resource.versions.title')
  const fallback = 'resource.versions.operationFailed'
  try {
    const result = await check('check')
    if (!result?.report || result.error) throw result
    // 开发桌面比较本地工作树；普通桌面按版本服务的既定发布源检查。
    const { sources, worktree } = result.report
    if (sources.some(source => source.release?.status === 'update')) {
      showNotification('info', title, t(worktree ? 'resource.versions.worktree.update' : 'resource.versions.update'))
    } else if (!sources.some(source => source.release?.status)) {
      throw new Error(sources.find(source => source.release?.error)?.release?.error ?? '没有版本比较结果')
    }
  } catch (cause) {
    showNotification('warning', title, t(handledFailure('version_check', cause, { notice: fallback, phase: 'startup' })))
  }
}
onMounted(() => watch(ready, async active => {
  if (!active || recovery.value) return
  const desktop = window.ssmt4Desktop
  // 宿主持有任务；每个窗口只恢复一次订阅，不因设置页或下载中心卸载而结束。
  versionJobs.restore()
  if (preferences.values.checkUpdatesOnStart && desktop?.versionCheck) void checkStartupVersion(desktop.versionCheck)
  if (!desktop?.resourceMissing) return
  // F5 沿用窗口的启动参数；目录可能已找回，仅在首次提示前复核实际状态。
  try {
    const state = await desktop.resourceCheck('read')
    if (state && !state.error) return observe(state)
    if (state?.error) {
      const notice = resourceErrorKey(state.errorCode) ?? state.error
      startupFailure.value = state.operationId ? handledFailure('resources_check', state, { notice, phase: 'startup' }) : notice
    }
    missingDirectory.value = state?.directory ?? ''
  } catch (cause) {
    startupFailure.value = handledFailure('resources_check', cause, { notice: 'app.resources.unreachable', phase: 'startup' })
    missingDirectory.value = ''
  }
}, { immediate: true, flush: 'post' }))
onBeforeUnmount(() => versionJobs.stop())
if (import.meta.client && !recovery.value) {
  // 松手后继续预览到保存回执返回，避免原生窗口按钮在拖动和写盘之间跳动。
  watch(() => preferences.drafts.titlebarHeight ?? (preferences.busy ? titlebarHeight.value : null),
    height => window.ssmt4Preferences?.previewTitlebarHeight(height), { immediate: true })
}
</script>

<template>
  <div class="app" :style="{ '--titlebar-height': titlebarHeight + 'px' }">
    <NuxtRouteAnnouncer />
    <AppNav v-if="ready && !recovery" />
    <div v-else-if="!recovery" aria-hidden="true" class="app__drag" />
    <main class="app__main">
      <SettingsView v-if="recovery" />
      <NuxtPage v-else-if="ready" />
      <OnboardingWizard v-else-if="snapshot || preview" :version="snapshot?.version ?? t('onboarding.previewVersion')"
        :saving="saving" :completion-error="completionError" :can-complete="canComplete" @complete="complete" />
      <p v-else class="app__startup" role="status">{{ failure ? 'SSMT4-Linux' : t('onboarding.reading') }}</p>
    </main>
    <ResourceLossNotice v-if="ready && missingDirectory !== null" :directory="missingDirectory" :failure="startupFailure" />
  </div>
</template>

<style scoped>
.app {
  position: relative;
  isolation: isolate;
  display: flex;
  flex-direction: column;
  min-block-size: 100dvh;
  overflow: clip;
  border: 1px solid var(--surface-border);
  border-block-end-color: var(--focus);
  border-radius: 0 0 1rem 1rem;
}

/* 引导不使用业务标题栏，但仍须给系统按钮及拖动窗口留出独立区域。 */
.app__drag { flex: none; height: var(--titlebar-height); -webkit-app-region: drag; }
.app__startup { margin: auto; color: var(--muted); }

.app__main {
  display: flex;
  flex: 1;
  min-inline-size: 0;
}
</style>
