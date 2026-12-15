<script setup lang="ts">
import { diagnosticText, handledFailure } from '@/diagnostics/operations'
import { showNotification, type FeedbackType } from '@/features/feedback/notifications'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/stat.css'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { usePreferencesStore } from '@/stores/preferences'
import 'daisyui/components/toggle.css'
import type { ProgramVersions } from '@/desktop/bridge'
import notesFile from '../../../../.version?raw'

type ReleaseStatus = NonNullable<NonNullable<ProgramVersions['sources'][number]['release']>['status']>

const t = useUiText()
// 说明属于当前构建，不依赖版本服务回执；正文按原文展示，不作为 HTML 解析。
const { added, fixed, removed }: Record<'added' | 'fixed' | 'removed', string[]> = JSON.parse(notesFile)
const notes = { added, fixed, removed }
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
  prerelease_only: ['resource.versions.prereleaseOnly', 'info'],
  preview_unsupported: ['resource.versions.previewUnsupported', 'warning'],
  unavailable: ['resource.versions.unavailable', 'info'],
}
useFeedbackNotice(() => failure.value ? {
  type: 'error', title: t('resource.versions.title'), text: failure.value.text, windowScope: true,
  action: { label: t('resource.retry'), run: () => failure.value && run(failure.value.action), disabled: () => busy.value },
} : undefined)

const release = computed(() => {
  const index = report.value?.recommendedIndex
  return index === undefined ? undefined : report.value?.sources[index]?.release
})
const offlineWorktree = computed(() => report.value?.worktree && !report.value.includePrereleases)
const candidateLabel = computed(() => {
  if (offlineWorktree.value && !preferences.values.includePrereleases) return 'resource.versions.worktree.latest'
  return release.value?.prerelease || release.value?.status === 'prerelease_only'
    ? 'resource.versions.prerelease' : 'resource.versions.latest'
})
function publishReport(action: CheckAction, result: ProgramVersions) {
  report.value = result
  const candidate = release.value
  if (candidate?.status) {
    const [label, type, worktreeLabel] = labels[candidate.status]
    const key = candidate.prerelease && candidate.status === 'update' ? 'resource.versions.previewUpdate'
      : offlineWorktree.value && worktreeLabel ? worktreeLabel : label
    showNotification(type, t('resource.versions.title'), t(key, candidate.tag ? { tag: candidate.tag } : undefined))
  } else if (candidate?.error) {
    failure.value = { text: diagnosticText(candidate, t), action }
  } else if (!result.sources.length) {
    showNotification('warning', t('resource.versions.title'), t('resource.versions.noSources'))
  } else if (action === 'check') {
    failure.value = { text: t('resource.versions.operationFailed'), action }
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
    const command = action === 'check' && preferences.values.includePrereleases ? 'check-preview' : action
    const reply = index === undefined ? await bridge(command) : await bridge(command, index)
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
async function changeChannel(include: boolean) {
  await preferences.update(['includePrereleases', include])
  if (preferences.values.includePrereleases !== include) return
  // 撤销上一渠道的发布页授权；切换设置本身不联网。
  report.value = undefined
  await run('read')
}

useInitialPageLoad(() => busy.value)
onMounted(() => {
  if (bridge) void run('read')
  else showNotification('info', t('resource.versions.title'), t('resource.desktopOnly'))
})
</script>

<template>
  <SettingsForm class="maintenance-settings" :title="t('resource.versions.title')">
    <template v-if="bridge" #action>
      <button type="button" class="btn btn-sm" :disabled="busy || preferences.busy" @click="run('check')">
        <AppIcon name="refresh" />{{ t(busy ? 'resource.loading' : preferences.values.includePrereleases ? 'resource.versions.checkPreview'
          : report?.worktree ? 'resource.versions.worktree.check' : 'resource.versions.check') }}
      </button>
    </template>
    <label v-if="bridge" class="maintenance-row">
      <span>{{ t('onboarding.experience.updates') }}</span>
      <input type="checkbox" class="toggle toggle-primary" :checked="preferences.values.checkUpdatesOnStart" :disabled="preferences.busy"
        @change="preferences.update(['checkUpdatesOnStart', ($event.target as HTMLInputElement).checked])" />
    </label>
    <label v-if="bridge" class="maintenance-row">
      <span>{{ t('resource.versions.includePrereleases') }}</span>
      <input id="include-prereleases" type="checkbox" class="toggle toggle-primary" :checked="preferences.values.includePrereleases"
        :disabled="busy || preferences.busy" @change="changeChannel(($event.target as HTMLInputElement).checked)" />
    </label>
    <section v-if="bridge" class="card card-border version" :aria-label="t('resource.versions.title')">
      <div class="card-body">
        <div class="stats">
          <div class="stat">
            <div class="stat-title">{{ t(report?.worktree ? (report.includePrereleases ? 'resource.versions.worktree.latest' : 'resource.versions.worktree.local') : 'resource.versions.local') }}</div>
            <div class="stat-value"><bdi>{{ report?.local ?? '—' }}</bdi></div>
            <div v-if="report" class="stat-desc">{{ t('resource.versions.build', { id: report.build }) }}</div>
          </div>
          <div class="stat">
            <div class="stat-title">{{ t(candidateLabel) }}</div>
            <div class="stat-value"><bdi>{{ release?.tag ?? '—' }}</bdi></div>
          </div>
        </div>
        <div v-if="!offlineWorktree && !failure && release?.status === 'update'" class="card-actions">
          <button type="button" class="btn btn-sm btn-primary" :disabled="busy || preferences.busy" @click="run('open', report?.recommendedIndex)">
            <AppIcon name="external" />{{ t('resource.versions.openRelease') }}
          </button>
        </div>
      </div>
    </section>
    <section class="card card-border release-notes" aria-labelledby="version-notes-title">
      <div class="card-body">
        <h3 id="version-notes-title" class="card-title">{{ t('resource.versions.notes.title') }}</h3>
        <div v-for="(entries, group) in notes" :key="group">
          <h4>{{ t(`resource.versions.notes.${group}`) }}</h4>
          <ul>
            <li v-for="(entry, index) in entries" :key="index">{{ entry }}</li>
          </ul>
        </div>
      </div>
    </section>
  </SettingsForm>
</template>

<style scoped>
.card { background: var(--appearance-card); border-color: var(--appearance-border); }
.card-body { gap: 1rem; padding: 1.25rem var(--group-inset); }
.release-notes :is(h3, h4, ul) { margin: 0; }
.release-notes h4 { font-weight: 600; }
.release-notes ul { margin-block-start: 0.25rem; padding-inline-start: 1.25rem; list-style: disc; overflow-wrap: anywhere; }
/* 版本号可能是较长的预发布标签，窄窗口下两栏改为上下排列。 */
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr)); border: 1px solid var(--appearance-border); }
.stat { padding: 1rem 1.25rem; row-gap: 0.25rem; }
.stat-value { overflow: hidden; font-size: 1.875rem; font-weight: 700; font-variant-numeric: tabular-nums; text-overflow: ellipsis; }
.card-actions { justify-content: end; }
</style>
