<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/steps.css'
import { ElDialog } from 'element-plus/es/components/dialog/index'
import 'element-plus/es/components/dialog/style/css'
import AgreementsStep from './AgreementsStep.vue'
import AlphaStep from './AlphaStep.vue'
import EnvironmentStep from './EnvironmentStep.vue'
import ExperienceStep from './ExperienceStep.vue'
import ReadyStep from './ReadyStep.vue'
import RisksStep from './RisksStep.vue'
import RuntimeStep from './RuntimeStep.vue'
import StorageStep from './StorageStep.vue'
import WelcomeStep from './WelcomeStep.vue'
import { usePreferencesStore } from '@/stores/preferences'
import { useStorageStore } from '@/stores/storage/locations'

const props = defineProps<{ version: string, saving: boolean, completionError: string, canComplete: boolean }>()
const emit = defineEmits<{ complete: [] }>()

const t = useUiText()
const steps = [
  'onboarding.steps.welcome', 'onboarding.steps.privacy', 'onboarding.steps.risks',
  'onboarding.steps.system', 'onboarding.steps.storage', 'onboarding.steps.runtime',
  'onboarding.steps.preferences', 'onboarding.steps.alpha', 'onboarding.steps.ready',
] as const
const lastStep = steps.length - 1
// 页码只控制弹窗内的正文，宿主数据库只保存引导开始或完成。
const current = ref(0)
const atAlpha = computed(() => steps[current.value] === 'onboarding.steps.alpha')
const furthest = ref(0)
const headings = ['welcome-heading', 'agreements-heading', 'risks-heading', 'environment-heading',
  'storage-heading', 'runtime-heading', 'experience-heading', 'alpha-heading', 'ready-heading']
// 阅读确认只在本次向导内跨页保留，不写入宿主。
const termsAccepted = ref(false)
const privacyRead = ref(false)
const risksRead = ref(false)
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const preferences = usePreferencesStore()
const storage = useStorageStore()
const environment = shallowRef<{ state: 'idle' | 'checking' | 'complete' | 'partial' | 'failed', warnings: number }>({ state: 'idle', warnings: 0 })
const runtime = shallowRef<{ state: 'idle' | 'checking' | 'ready' | 'deferred' | 'incomplete', warnings: number }>({ state: 'idle', warnings: 0 })
const resourcePath = ref<string>()
const resourceBusy = ref(false)
const logsEnabled = ref<boolean>()
const logsBusy = ref(false)
const busy = computed(() => props.saving || environment.value.state === 'checking' || storage.busy || resourceBusy.value
  || logsBusy.value || preferences.busy)
const blocked = computed(() => {
  switch (current.value) {
    case 1: return !termsAccepted.value || !privacyRead.value
    case 2: return !risksRead.value
    case 3: return environment.value.state === 'idle' && Boolean(desktop?.systemInfo || desktop?.systemDependencies)
    case 4: return Boolean(desktop?.storage && !storage.snapshot)
    case 5: return !['ready', 'deferred'].includes(runtime.value.state)
    case lastStep: return !props.canComplete
    default: return false
  }
})
const page = useTemplateRef<HTMLElement>('page')
function checkSummary(key: string, report: { state: string, warnings: number }) {
  const label = t(`${key}.state.${report.state}`)
  return report.warnings ? `${label} · ${t('onboarding.ready.warnings', { count: report.warnings })}` : label
}

const confirmed = () => t('onboarding.ready.agreed')
const unverified = () => t('onboarding.ready.unverified')
const enabled = (state: boolean) => t(state ? 'settings.logs.enabled' : 'settings.logs.disabled')
const environmentSummary = computed(() => checkSummary('onboarding.environment', environment.value))
const runtimeSummary = computed(() => checkSummary('onboarding.runtime', runtime.value))
const dataPath = computed(() => storage.snapshot?.active.data)
const rows = computed(() => [
  { label: 'onboarding.steps.privacy', text: confirmed() },
  { label: 'onboarding.steps.risks', text: confirmed() },
  { label: 'onboarding.steps.system', text: environmentSummary.value },
  { label: 'onboarding.steps.runtime', text: runtimeSummary.value },
  { label: 'settings.storage.dataDirectory', text: dataPath.value ?? unverified() },
  { label: 'onboarding.storage.resources', text: resourcePath.value ?? unverified() },
  { label: 'onboarding.storage.games', text: dataPath.value ? `${dataPath.value.replace(/\/$/, '')}/Game` : unverified() },
  { label: 'settings.general.theme', text: preferences.unconfirmed ? unverified() : t(`onboarding.experience.theme.${preferences.values.theme}`) },
  { label: 'onboarding.experience.updates', text: preferences.unconfirmed ? unverified() : enabled(preferences.values.checkUpdatesOnStart) },
  { label: 'onboarding.experience.telemetry', text: enabled(false) },
  { label: 'settings.logs.writeFiles', text: logsEnabled.value === undefined ? unverified() : enabled(logsEnabled.value) },
  { label: 'onboarding.steps.alpha', text: confirmed() },
])

const warnings = computed(() => {
  const messages: string[] = []
  if (environment.value.state !== 'complete' || environment.value.warnings) messages.push(`${t('onboarding.steps.system')}：${environmentSummary.value}`)
  if (runtime.value.state !== 'ready') messages.push(`${t('onboarding.steps.runtime')}：${runtimeSummary.value}`)
  if (storage.snapshot?.pending) messages.push(t('onboarding.storage.reportPending', { path: storage.snapshot.next.data }))
  if (storage.readError) messages.push(storage.readError)
  if (!resourcePath.value) messages.push(t('onboarding.storage.resourceUnavailable'))
  if (logsEnabled.value === undefined) messages.push(t('onboarding.ready.logsUnknown'))
  return messages
})

async function showStep(index: number) {
  if (busy.value || index < 0 || index >= steps.length) return
  current.value = index
  // 显示过的检测与配置页保留结果；返回不再次联网或覆盖正在查看的快照。
  furthest.value = Math.max(furthest.value, index)
  // 离开旧页按钮后，把焦点交给新正文，不带过去上一页的滚动位置。
  await nextTick()
  if (!page.value) return
  page.value.scrollTop = 0
  page.value.focus({ preventScroll: true })
}

function advance() {
  if (busy.value || blocked.value) return
  if (current.value === lastStep) emit('complete')
  else void showStep(current.value + 1)
}
</script>

<template>
  <ElDialog :model-value="true" :title="t('onboarding.welcome.dialog')"
    class="onboarding-dialog" modal-class="onboarding-overlay" header-class="onboarding-caption"
    body-class="onboarding-content"
    align-center width="min(68rem, 93vw)" :show-close="false" :close-on-click-modal="false" :close-on-press-escape="false">
    <div class="wizard-layout">
      <aside class="outline" :aria-label="t('onboarding.welcome.outline')">
        <h2>{{ t('onboarding.welcome.outline') }}</h2>
        <ol class="steps steps-vertical">
          <li v-for="(step, index) in steps" :key="step" class="step"
            :class="{ 'step-primary': index === current }" :aria-current="index === current ? 'step' : undefined">
            {{ t(step) }}
          </li>
        </ol>
        <p class="compact-step">{{ t('onboarding.welcome.position', { step: current + 1, total: steps.length }) }} · {{ t(steps[current]!) }}</p>
      </aside>

      <div class="wizard-main">
        <section ref="page" class="wizard-page" :aria-labelledby="headings[current]" tabindex="0">
          <WelcomeStep v-if="current === 0" :version="version" />
          <AgreementsStep v-else-if="current === 1" v-model:terms-accepted="termsAccepted" v-model:privacy-read="privacyRead" />
          <RisksStep v-else-if="current === 2" v-model="risksRead" />
          <EnvironmentStep v-if="furthest >= 3" v-show="current === 3" @report="environment = $event" />
          <StorageStep v-if="furthest >= 4" v-show="current === 4" v-model="resourcePath" v-model:busy="resourceBusy" />
          <RuntimeStep v-if="furthest >= 5" v-show="current === 5" @report="runtime = $event" />
          <ExperienceStep v-if="furthest >= 6" v-show="current === 6" v-model:log-enabled="logsEnabled" v-model:busy="logsBusy" />
          <AlphaStep v-if="atAlpha" />
          <ReadyStep v-else-if="current === lastStep" :rows="rows" :warnings="warnings" :can-finish="canComplete" :saving="saving" :error="completionError" />
        </section>
        <footer class="onboarding-actions">
          <button v-if="current !== 0" type="button" class="btn" :disabled="busy" @click="showStep(current - 1)">{{ t('onboarding.back') }}</button>
          <button v-if="atAlpha && desktop?.declineOnboarding" type="button" class="btn" @click="desktop.declineOnboarding()">
            {{ t('onboarding.alpha.decline') }}
          </button>
          <button type="button" class="btn btn-primary" :disabled="busy || blocked" @click="advance">
            {{ t(atAlpha ? 'onboarding.alpha.accept' : current === lastStep ? 'onboarding.finish' : 'onboarding.next') }}
          </button>
        </footer>
      </div>
    </div>
  </ElDialog>
</template>

<style scoped>
/* 遮罩止于原生标题栏下方，未走完引导仍能拖动或关闭窗口。 */
:global(.onboarding-overlay.el-overlay), :global(.onboarding-overlay .el-overlay-dialog) { top: var(--titlebar-height); }
:global(.el-dialog.onboarding-dialog) {
  --el-dialog-bg-color: var(--surface);
  --el-dialog-padding-primary: 0;
  --el-dialog-border-radius: 0.625rem;
  --el-text-color-primary: var(--text);
  --el-text-color-regular: var(--text);
  display: flex;
  flex-direction: column;
  block-size: calc((100dvh - var(--titlebar-height)) * 0.85);
  overflow: hidden;
  border: 1px solid var(--surface-border);
}
:global(.el-dialog__header.onboarding-caption) {
  flex: none;
  padding: 0.875rem 1.25rem;
  text-align: center;
}
:global(.onboarding-content) {
  flex: 1;
  min-block-size: 0;
  container: onboarding / size;
}
.onboarding-actions {
  display: flex;
  justify-content: flex-end;
  gap: 0.75rem;
  padding: 0.625rem clamp(1rem, 3vw, 2rem);
  --depth: 0;
  --border: 1px;
  border-block-start: 1px solid var(--surface-border);
}
.onboarding-actions .btn {
  --color-base-200: var(--sidebar);
  --color-base-300: var(--surface-border);
  --color-base-content: var(--text);
  --color-primary: var(--focus);
  --color-primary-content: var(--canvas);
  --radius-field: 0.375rem;
}
/* 全局原生按钮继承正文色，这里恢复主题为主操作提供的对比色。 */
.onboarding-actions .btn-primary:enabled { color: var(--color-primary-content); }
.wizard-layout {
  display: grid;
  grid-template-columns: clamp(14rem, 22vw, 17rem) minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr);
  block-size: 100%;
  border-block-start: 1px solid var(--surface-border);
}
.outline {
  --color-base-300: var(--surface-border);
  --color-base-content: var(--muted);
  --color-primary: var(--focus);
  --color-primary-content: var(--canvas);
  padding: 2.25rem clamp(1rem, 2vw, 2rem);
  border-inline-end: 1px solid var(--surface-border);
  background: var(--sidebar);
}
.outline h2 { margin: 0 0 0 0.25rem; font-size: 1rem; font-weight: 600; }
.steps { display: grid; margin: 1.25rem 0 0; padding: 0; }
.step { min-height: 3rem; text-align: start; font-size: 0.875rem; color: var(--muted); }
.step::before { width: 2px; }
.step[aria-current] { color: var(--text); font-weight: 650; }
.compact-step { display: none; margin: 0; }
/* 底栏在正文这一列，不占用步骤栏高度。 */
.wizard-main { display: grid; grid-template-rows: minmax(0, 1fr) auto; min-inline-size: 0; }
.wizard-page { min-inline-size: 0; overflow: auto; padding: clamp(2rem, 5vw, 4rem); }
.wizard-page:focus-visible { outline: 2px solid var(--focus); outline-offset: -2px; }

/* 正文过长时只滚动右侧；空间不足时把目录收成一行当前步骤。 */
@container onboarding (max-width: 44rem) or (max-height: 34.5rem) {
  .wizard-layout { grid-template-columns: minmax(0, 1fr); grid-template-rows: auto minmax(0, 1fr); }
  .outline { padding: 0.75rem 1.25rem; border: 0; border-block-end: 1px solid var(--surface-border); }
  .outline h2, .steps { display: none; }
  .compact-step { display: block; font-size: 0.875rem; color: var(--muted); }
  .wizard-page { --welcome-description-gap: 1.5rem; padding: 1.75rem 1.25rem; }
}
</style>
