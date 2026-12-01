<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import { showNotification, type FeedbackType } from '@/features/feedback/notifications'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/stat.css'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { usePreferencesStore } from '@/stores/preferences'
import 'daisyui/components/toggle.css'
import type { ProgramVersions } from '@/desktop/bridge'

type ReleaseStatus = NonNullable<NonNullable<ProgramVersions['sources'][number]['release']>['status']>

const t = useUiText()
const preferences = usePreferencesStore()
const bridge = import.meta.client ? window.ssmt4Desktop?.versionCheck : undefined
const report = ref<ProgramVersions>()
const busy = ref(false)
type CheckAction = 'read' | 'check'
const failure = shallowRef<{ text: string, action: CheckAction }>()
const labels: Record<ReleaseStatus, [string, FeedbackType, string?]> = {
  update: ['resource.versions.update', 'info', 'resource.versions.worktree.update'],
  current: ['resource.versions.current', 'success', 'resource.versions.worktree.current'],
  local_newer: ['resource.versions.localNewer', 'info', 'resource.versions.worktree.localNewer'],
  unknown: ['resource.versions.unknown', 'warning'],
  unavailable: ['resource.versions.unavailable', 'warning'],
}
useFeedbackNotice(() => failure.value ? {
  type: 'error', title: t('resource.versions.title'), text: failure.value.text, windowScope: true,
  action: { label: t('resource.retry'), run: () => failure.value && run(failure.value.action), disabled: () => busy.value },
} : undefined)

// 页面只展示一个结论：优先取第一个给出比较结果的发布源，全部失败时才展示首个来源的错误。
const pick = computed(() => {
  const sources = report.value?.sources ?? []
  const index = Math.max(0, sources.findIndex(source => source.release?.status))
  return { index, release: sources[index]?.release }
})
function publishReport(action: CheckAction, result: ProgramVersions) {
  report.value = result
  const release = pick.value.release
  if (release?.status) {
    const [label, type, worktreeLabel] = labels[release.status]
    showNotification(type, t('resource.versions.title'), t(result.worktree && worktreeLabel ? worktreeLabel : label))
  } else if (release?.error) {
    failure.value = { text: release.error, action }
  } else if (!result.sources.length) {
    showNotification('warning', t('resource.versions.title'), t('resource.versions.noSources'))
  }
}

async function run(action: CheckAction | 'open', index?: number) {
  if (!bridge || busy.value) return
  busy.value = true
  const opening = action === 'open'
  const fallback = t(opening ? 'resource.versions.browserFailed' : 'resource.connectionFailed')
  function failed(notice: string) {
    if (opening) showNotification('error', t('resource.versions.openRelease'), notice)
    else failure.value = { text: notice, action }
  }
  try {
    const reply = index === undefined ? await bridge(action) : await bridge(action, index)
    if (!reply) return failed(fallback)
    if (reply.error) {
      const notice = reply.errorCode === 'VERSION_CHECK_REQUIRED' ? t('resource.versions.recheck')
        : opening ? fallback : reply.errorCode === 'VERSION_OPERATION_FAILED' ? t('resource.versions.operationFailed') : reply.error
      return failed(reply.operationId ? handledFailure('version_check', reply, { notice, phase: action }) : notice)
    }
    if (opening) {
      if (reply.opened !== true) failed(fallback)
    } else if (reply.report) {
      failure.value = undefined
      publishReport(action, reply.report)
    } else {
      failed(fallback)
    }
  } catch (cause) {
    failed(handledFailure('version_check', cause, { notice: fallback, phase: action }))
  } finally {
    busy.value = false
  }
}
onMounted(() => {
  if (bridge) void run('read')
  else showNotification('info', t('resource.versions.title'), t('resource.desktopOnly'))
})
</script>

<template>
  <SettingsForm class="maintenance-settings" :title="t('resource.versions.title')">
    <template v-if="bridge" #action>
      <button type="button" class="btn btn-sm" :disabled="busy" @click="run('check')">
        <AppIcon name="refresh" />{{ t(busy ? 'resource.loading' : report?.worktree ? 'resource.versions.worktree.check' : 'resource.versions.check') }}
      </button>
    </template>
    <label v-if="bridge" class="maintenance-row">
      <span>{{ t('onboarding.experience.updates') }}</span>
      <input type="checkbox" class="toggle toggle-primary" :checked="preferences.values.checkUpdatesOnStart" :disabled="preferences.busy"
        @change="preferences.update(['checkUpdatesOnStart', ($event.target as HTMLInputElement).checked])" />
    </label>
    <section v-if="bridge" class="card card-border version" :aria-label="t('resource.versions.title')">
      <div class="card-body">
        <div class="stats">
          <div class="stat">
            <div class="stat-title">{{ t(report?.worktree ? 'resource.versions.worktree.local' : 'resource.versions.local') }}</div>
            <div class="stat-value"><bdi>{{ report?.local ?? '—' }}</bdi></div>
            <div class="stat-desc">SSMT4-Linux</div>
          </div>
          <div class="stat">
            <div class="stat-title">{{ t(report?.worktree ? 'resource.versions.worktree.latest' : 'resource.versions.latest') }}</div>
            <div class="stat-value"><bdi>{{ pick.release?.tag ?? '—' }}</bdi></div>
          </div>
        </div>
        <div v-if="!report?.worktree && !failure && pick.release?.status === 'update'" class="card-actions">
          <button type="button" class="btn btn-sm btn-primary" :disabled="busy" @click="run('open', pick.index)">
            <AppIcon name="external" />{{ t('resource.versions.openRelease') }}
          </button>
        </div>
      </div>
    </section>
  </SettingsForm>
</template>

<style scoped>
.version { background: var(--appearance-card); border-color: var(--appearance-border); }
.version .card-body { gap: 1rem; padding: 1.25rem var(--group-inset); }
/* 版本号可能是较长的预发布标签，窄窗口下两栏改为上下排列。 */
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr)); border: 1px solid var(--appearance-border); }
.stat { padding: 1rem 1.25rem; row-gap: 0.25rem; }
.stat-value { overflow: hidden; font-size: 1.875rem; font-weight: 700; font-variant-numeric: tabular-nums; text-overflow: ellipsis; }
.card-actions { justify-content: end; }
</style>
