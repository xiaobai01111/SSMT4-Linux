<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import AppNav from '@/components/layout/AppNav.vue'
import RouteProgressBar from '@/components/layout/RouteProgressBar.vue'
import { attachRouterProgress } from '@/composables/useNavigationProgress'
import { useOnboarding } from '@/composables/useOnboarding'
import ResourceLossNotice from '@/components/settings/maintenance/ResourceLossNotice.vue'
import { resourceErrorKey, useMissingResourceDirectory } from '@/composables/settings/useMissingResourceDirectory'
import { provideRecoveryCheck, shouldRetryResourceCheck } from '@/composables/settings/useRecoveryCheck'
import { checkBrowserStorage } from '@/features/storage/browser'
import { usePreferencesStore } from '@/stores/preferences'
import { showNotification } from '@/features/feedback/notifications'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import { selectVersionRelease } from '@/desktop/version-check'

// 静态桌面和已完成引导的档案不需要下载向导及八个步骤的依赖。
const OnboardingWizard = defineAsyncComponent(() => import('@/components/onboarding/OnboardingWizard.vue'))

const preferences = usePreferencesStore()
const { ready, snapshot, failure, preview, saving, completionError, canComplete, complete } = useOnboarding()
const t = useUiText()
const versionJobs = useVersionJobsStore()
const titlebarHeight = computed(() => preferences.appearance.titlebarHeight)
const { directory: missingDirectory, observe, failure: startupFailure } = useMissingResourceDirectory()
const startupVersionFailure = shallowRef<{ text: string, retry: () => Promise<void> }>()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const startupAnomaly = { key: desktop?.recovery ? 'dataRecovery.temporaryProfile' : 'dataRecovery.startupNotice' }
const startupIssue = shallowRef<{ key: string, operationId?: string } | undefined>(desktop?.startupIssue || desktop?.recovery ? startupAnomaly : undefined)
const startupResourcePending = ref(false)
const startingBrowser = ref(!!desktop && !desktop.recovery)
const router = useRouter()
attachRouterProgress(router)
const main = useTemplateRef<HTMLElement>('main')
const inRecoveryCenter = computed(() => router.currentRoute.value.name === 'settings' && router.currentRoute.value.query.section === 'data-recovery')

// 顶层内容区跨路由复用；切换页面路径时归零滚动位置，同页查询参数变更保持当前位置。
watch(() => router.currentRoute.value.path, () => {
  if (main.value) main.value.scrollTop = 0
})

provideRecoveryCheck(desktop?.metadata, {
  pending: startupResourcePending,
  starting: startingBrowser,
  onResult(reply, pageOpen) {
    if (reply && 'value' in reply) {
      if (startupResourcePending.value) startupResourcePending.value = shouldRetryResourceCheck(reply.value)
      if (desktop?.recovery || reply.value.mode === 'recovery') startupIssue.value = startupAnomaly
      else if (!reply.value.pending) startupIssue.value = undefined
    } else {
      startupResourcePending.value = false
      // 设置页已展示本次校验错误时，不另开一个启动通知。
      if (!pageOpen) startupIssue.value = { key: 'dataRecovery.error.check', operationId: reply?.operationId }
    }
  },
})
// 浏览器首次核对只限制其写入，不阻断导航或 Rust 业务操作。
if (startingBrowser.value) {
  void checkBrowserStorage('start').then(result => {
    if (result?.needsAttention) startupIssue.value = startupAnomaly
    startupResourcePending.value = result?.mode === 'normal' && result.resourcePending === true && !startupIssue.value
  }, () => { startupIssue.value = startupAnomaly }).finally(() => { startingBrowser.value = false })
}

// 已进入处理页时让出校验按钮；离开后仍按最近一次真实回执提醒。
useFeedbackNotice(() => startupIssue.value && !inRecoveryCenter.value ? {
  type: 'warning', title: t('dataRecovery.startupTitle'), id: 'data-recovery-startup', windowScope: true, persistent: true,
  text: t(startupIssue.value.key)
    + (startupIssue.value.operationId ? ` ${t('dataRecovery.diagnostic', { id: startupIssue.value.operationId })}` : ''),
  action: { label: t('dataRecovery.startupOpen'), run: () => router.push({ name: 'settings', query: { section: 'data-recovery' } }) },
} : undefined)

useFeedbackNotice(() => preferences.unconfirmed ? {
  type: 'warning', title: t('settings.preferences.title'), text: t('configSave.unconfirmed'), persistent: true,
  action: { label: t('configSave.readCurrent'), run: () => preferences.update(), disabled: () => preferences.busy },
} : undefined)

async function checkStartupVersion(check: NonNullable<Window['ssmt4Desktop']>['versionCheck']) {
  const title = t('resource.versions.title')
  const fallback = 'resource.versions.operationFailed'
  try {
    const result = await check('check')
    if (!result?.report || result.error) throw result
    // 启动时仍通知任一来源的正式更新；只有没有更新时才显示选中的预发布或空列表。
    const { sources, worktree } = result.report
    const { release } = selectVersionRelease(sources)
    if (!release?.status) throw new Error(release?.error ?? '没有版本比较结果')
    startupVersionFailure.value = undefined
    if (sources.some(source => source.release?.status === 'update')) {
      showNotification('info', title, t(worktree ? 'resource.versions.worktree.update' : 'resource.versions.update'))
    } else if (release.status === 'prerelease_only') {
      showNotification('info', title, t('resource.versions.prereleaseOnly', { tag: release.tag }))
    } else if (release.status === 'unavailable') {
      showNotification('info', title, t('resource.versions.unavailable'))
    }
  } catch (cause) {
    startupVersionFailure.value = {
      text: handledFailure('version_check', cause, { notice: fallback, phase: 'startup' }),
      retry: () => checkStartupVersion(check),
    }
  }
}
// 重试只重跑版本检查，不重新初始化其他启动任务。
useFeedbackNotice(() => startupVersionFailure.value && {
  type: 'warning', title: t('resource.versions.title'), text: t(startupVersionFailure.value.text), windowScope: true,
  action: { label: t('resource.retry'), run: startupVersionFailure.value.retry },
})
onMounted(() => watch(ready, async active => {
  if (!active) return
  // 宿主持有任务；每个窗口只恢复一次订阅，不因设置页或下载中心卸载而结束。
  if (desktop?.databaseReady) versionJobs.restore()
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
if (import.meta.client) {
  // 松手后继续预览到保存回执返回，避免原生窗口按钮在拖动和写盘之间跳动。
  watch(() => preferences.drafts.titlebarHeight ?? (preferences.busy ? titlebarHeight.value : null),
    height => window.ssmt4Preferences?.previewTitlebarHeight(height), { immediate: true })
}
</script>

<template>
  <div class="app" :style="{ '--titlebar-height': titlebarHeight + 'px' }">
    <NuxtRouteAnnouncer />
    <AppNav v-if="ready" />
    <div v-else aria-hidden="true" class="app__drag" />
    <RouteProgressBar v-if="ready" />
    <main ref="main" class="app__main">
      <NuxtPage v-if="ready" />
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
  block-size: 100dvh;
  overflow: clip;
  border: 1px solid var(--surface-border);
  border-block-end-color: var(--focus);
  border-radius: 0 0 1rem 1rem;
}

/* 引导不使用业务标题栏，但仍须给系统按钮及拖动窗口留出独立区域。 */
.app__drag { flex: none; height: var(--titlebar-height); -webkit-app-region: drag; }
.app__startup { margin: auto; color: var(--muted); }

/* 标题栏固定在视口顶部，超长视图只在下方内容区滚动。 */
.app__main {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-inline-size: 0;
  min-block-size: 0;
  overflow-y: auto;
  scrollbar-width: thin;
}

/* 顶层路由切换仅做轻量淡入，避免 transform 引起整屏容器滚动条闪动。 */
.app__main > :deep(*) {
  animation: view-enter 160ms var(--ease-enter) backwards;
}

@media (prefers-reduced-motion: reduce) {
  .app__main > :deep(*) {
    animation: none;
  }
}
</style>
