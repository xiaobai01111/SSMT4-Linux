<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/progress.css'
import 'daisyui/components/select.css'
import 'daisyui/components/table.css'
import { ElButton } from 'element-plus/es/components/button/index'
import 'element-plus/es/components/button/style/css'
import { runtimeFailureText, useVersionList } from '@/composables/settings/useProtonManager'
import { resourceErrorKey } from '@/composables/settings/useMissingResourceDirectory'
import { replyValue, type ProtonFamily, type ProtonLibrary, type SystemDependencies } from '@/desktop/bridge'
import { diagnosticText, handledFailure } from '@/diagnostics/operations'
import { formatBytes, jobProgress } from '@/features/downloads/jobs'
import { localOptions, releaseAction } from '@/features/runtime/proton'
import { versionLibraries } from '@/features/runtime/versionLibraries'
import { useResourceCheckStore } from '@/stores/resourceCheck'
import { useRuntimeDownload } from './useRuntimeDownload'

type RuntimeState = 'idle' | 'checking' | 'ready' | 'deferred' | 'incomplete'
type ComponentStatus = SystemDependencies['umu']
const emit = defineEmits<{ report: [result: { state: RuntimeState, warnings: number }] }>()
const t = useUiText()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const component = versionLibraries.find(library => library.setup)
const versions = desktop?.versions
const canImport = component?.actions.includes('import')
const canRemote = component?.actions.includes('remote')
const resources = useResourceCheckStore()
const unavailable = () => t('proton.manager.operationFailed', { kind: component?.label ?? '' })
// 使用独立列表，不挂载会自动读取远程清单的设置页，也不恢复全局队列订阅。
const readLocal = component?.actions.includes('local') && versions ? () => versions.local(component.id) : undefined
const readRemote = component && canRemote && versions ? (force?: boolean) => versions.remote(component.id, force) : undefined
const local = useVersionList<ProtonLibrary | null>(readLocal, null, unavailable)
const catalog = useVersionList<ProtonFamily[] | undefined>(readRemote, undefined, unavailable)
const { task, error: taskError, pending, tracked, running, enqueue, refresh: refreshTask, resume } =
  useRuntimeDownload({ bridge: desktop?.downloads, component: component?.actions.includes('install') ? component.id : undefined }, local.refresh, t)

const deferred = ref(false)
const scanned = ref(false)
const scanning = ref(false)
const importing = ref(false)
const importError = ref('')
const umu = ref<ComponentStatus>('unknown')
const releaseId = ref('')
const localVersions = computed(() => local.data.value?.versions ?? [])
// 受管版本缺少可核对的收据、外部目录不可用及旧源码包都不能算已准备。
const hasProton = computed(() => localVersions.value.some(item => !item.missing && item.packageType !== 'source'))
const protonStatus = computed<ComponentStatus>(() => {
  if (!local.data.value || local.error.value) return 'unknown'
  return hasProton.value ? 'available' : 'unavailable'
})
const failedFamilies = computed(() => catalog.data.value?.filter(family => family.error) ?? [])
// 安装使用宿主清单的附件标识，与显示名称无关；来源/清单失败时不把旧选项授权给安装。
const releaseChoices = computed(() => {
  if (!component?.actions.includes('install') || catalog.error.value || local.error.value) return []
  const actions = local.data.value?.releaseActions
  return (catalog.data.value ?? []).flatMap(family => family.versions.filter(release => releaseAction(family, release.id, actions) === 'install')
    .map(release => ({ ...release, family: family.name }))).sort((a, b) => b.published.localeCompare(a.published))
})
const progress = computed(() => task.value ? jobProgress(task.value, t) : undefined)
const selectedRelease = computed(() => releaseChoices.value.find(release => release.id === releaseId.value))

const resourceSource = computed(() => resources.state?.sources.find(source => source.id === resources.selected))
// 开发工作树支持本地比较，但没有可发布的远程候选。
const worktree = computed(() => resourceSource.value?.id === 'worktree')
const resourceError = computed(() => resources.readFailure || resourceErrorKey(resources.state?.errorCode) || resources.state?.error)
// 缺失由宿主单独标记，不能从空清单推断目录是否存在。
const resourceStatus = computed<ComponentStatus>(() => {
  if (resources.state?.missing) return 'unavailable'
  return !resources.state || resourceError.value ? 'unknown' : 'available'
})
// 更新只应用宿主锁定的预览；缺失目录则走现有整树恢复，不尝试逐项写入。
const transfer = computed(() => resources.state?.missing ? 'restore' : 'apply')
const showTransfer = computed(() => !!resourceSource.value && (resources.state?.missing || resources.state?.preview?.available))
const resourceIndex = computed(() => {
  const version = resources.state?.local?.resource
  return version ? `${t('resource.index')} · ${version}` : undefined
})
const tones = { available: 'badge-success', present: 'badge-warning', unavailable: 'badge-warning', unknown: 'badge-ghost' } as const
const rows = computed(() => [
  { name: t('onboarding.runtime.resources'), detail: t('onboarding.runtime.resourcesDetail'), status: resourceStatus.value,
    entries: [resources.state?.directory, resourceIndex.value].filter(Boolean) },
  ...(component ? [{ name: component.label, detail: t('onboarding.runtime.protonDetail'), status: protonStatus.value,
    entries: localOptions(localVersions.value, t).map(item => item.label) }] : []),
  { name: 'UMU', detail: t('settings.dependencies.umu'), status: umu.value, entries: [] },
])
// 警告按未就绪的组件计数，不把一个组件的多条诊断重复汇总。
const warnings = computed(() => scanned.value || deferred.value ? rows.value.filter(row => row.status !== 'available').length : 0)
const working = computed(() => scanning.value || !!resources.active || local.loading.value || catalog.loading.value || importing.value || pending.value)
const state = computed<RuntimeState>(() => {
  // 稍后配置是用户选择，不改写已检测的组件，也不撤销已提交的宿主下载。
  if (deferred.value) return 'deferred'
  if (working.value || running.value) return 'checking'
  if (!scanned.value) return 'idle'
  return warnings.value ? 'incomplete' : 'ready'
})
watch([state, warnings], ([state, warnings]) => emit('report', { state, warnings }), { immediate: true })

async function readUmu() {
  umu.value = 'unknown'
  // 保留宿主的证据等级；present 只表示检测到包或入口，非已通过依赖检查。
  try {
    const snapshot = await desktop?.systemDependencies()
    umu.value = snapshot?.umu ?? 'unknown'
  } catch (cause) {
    // 失败只留下未知状态，不能误报未安装或把包存在当成可执行。
    handledFailure('runtime_list', cause, t('settings.dependencies.failed'))
  }
}

async function refreshLocal() {
  if (!desktop || working.value) return
  scanning.value = true
  try {
    // 本页初次挂载和手动复核都只读本地；在线检查及传输各有独立按钮。
    await Promise.all([local.refresh(), readUmu(), resources.run('read')])
    scanned.value = true
  } finally {
    scanning.value = false
  }
}

async function importProton() {
  if (!component || !canImport || !versions || working.value || tracked.value || deferred.value) return
  importing.value = true
  importError.value = ''
  try {
    // 原生选择器取消时返回空，不清除版本库，也不触发下载。
    const result = await replyValue(versions.importInstalled(component.id), unavailable())
    if (result) await local.refresh()
  } catch (cause) {
    importError.value = handledFailure('runtime_change', cause, runtimeFailureText(cause, unavailable(), t))
  } finally {
    importing.value = false
  }
}

function downloadProton() {
  if (working.value || deferred.value || !selectedRelease.value) return
  return enqueue(selectedRelease.value.id)
}
onMounted(refreshLocal)
</script>

<template>
  <div class="document-step runtime-step">
    <header>
      <h1 id="runtime-heading">{{ t('onboarding.steps.runtime') }}</h1>
      <p>{{ t('onboarding.runtime.intro') }}</p>
    </header>

    <fieldset class="runtime-mode">
      <legend>{{ t('onboarding.runtime.mode') }}</legend>
      <div class="runtime-actions">
        <ElButton :type="deferred ? 'default' : 'primary'" :aria-pressed="!deferred" @click="deferred = false">
          {{ t('onboarding.runtime.recommended') }}
        </ElButton>
        <ElButton :type="deferred ? 'primary' : 'default'" :aria-pressed="deferred" @click="deferred = true">
          {{ t('onboarding.runtime.later') }}
        </ElButton>
      </div>
    </fieldset>
    <p role="status" class="runtime-status">{{ t(`onboarding.runtime.state.${state}`) }}</p>
    <p v-if="deferred">{{ t('onboarding.runtime.laterHint') }}</p>
    <p v-else-if="!desktop">{{ t('onboarding.runtime.desktopOnly') }}</p>

    <div class="document-table">
      <table class="table" aria-labelledby="runtime-heading">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.runtime.component') }}</th>
            <th scope="col">{{ t('onboarding.runtime.details') }}</th>
            <th scope="col">{{ t('onboarding.runtime.status') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in rows" :key="row.name">
            <th scope="row">{{ row.name }}</th>
            <td>
              {{ row.detail }}
              <ul v-if="row.entries.length" class="runtime-entries">
                <li v-for="(entry, index) in row.entries" :key="index"><bdi>{{ entry }}</bdi></li>
              </ul>
            </td>
            <td><span class="badge badge-soft" :class="tones[row.status]">{{ t(`settings.dependencies.${row.status}`) }}</span></td>
          </tr>
        </tbody>
      </table>
    </div>

    <template v-if="desktop && !deferred">
      <p>{{ t('onboarding.runtime.onlineHint') }}</p>
      <div class="runtime-actions">
        <ElButton :disabled="working" @click="refreshLocal">{{ t('onboarding.runtime.localCheck') }}</ElButton>
      </div>
      <section>
        <h2>{{ t('onboarding.runtime.resources') }}</h2>
        <p v-if="resourceSource">{{ worktree ? t('onboarding.runtime.localSource') : resourceSource.name }}</p>
        <p v-else-if="resources.state && !resourceError">{{ t('resource.noSources') }}</p>
        <p v-if="resources.state?.missing">{{ t('resource.missing.restoreLocation') }}</p>
        <p v-if="resourceError" class="runtime-error" role="alert">{{ t(resourceError) }}</p>
        <p v-if="resources.state?.preview?.available">{{ t('resource.updateAvailable') }}</p>
        <div class="runtime-actions">
          <ElButton v-if="resourceSource && !resources.state?.missing" :disabled="working" @click="resources.run('check')">
            {{ t(worktree ? 'resource.check' : 'onboarding.runtime.resourcesCheckOnline') }}
          </ElButton>
          <ElButton v-if="showTransfer && !worktree" type="primary" :disabled="working" @click="resources.run(transfer)">
            {{ t(`resource.${transfer}`) }}
          </ElButton>
        </div>
        <p v-if="resources.active === 'restore'" role="status">{{ t('resource.restoring') }}</p>
        <p v-if="resources.active === 'apply'" role="status">
          {{ t('resource.applying') }}
          <progress v-if="resources.total" class="progress progress-primary" :aria-label="t('resource.progress')"
            :value="resources.finished.size" :max="resources.total" />
        </p>
      </section>

      <section v-if="component && versions">
        <h2>Proton</h2>
        <p v-if="local.error.value || importError" class="runtime-error" role="alert">{{ t(local.error.value || importError) }}</p>
        <p v-else-if="protonStatus === 'unavailable'">{{ t('onboarding.runtime.protonNotDetected') }} {{ t('settings.dependencies.bsdtar') }}</p>
        <p v-for="message in local.data.value?.warnings" :key="message">{{ message }}</p>
        <div class="runtime-actions">
          <ElButton v-if="canImport" :disabled="working || tracked" @click="importProton">{{ t('proton.manager.import') }}</ElButton>
          <ElButton v-if="canRemote" :disabled="working || tracked" @click="catalog.refresh(true)">{{ t('onboarding.runtime.protonCheckOnline') }}</ElButton>
        </div>
        <p v-if="catalog.error.value" class="runtime-error" role="alert">{{ t(catalog.error.value) }}</p>
        <p v-for="family in failedFamilies" :key="family.id" class="runtime-error">{{ family.name }} · {{ diagnosticText(family, t) }}</p>
        <p v-if="catalog.data.value && !releaseChoices.length">{{ t('onboarding.runtime.protonNoRelease') }}</p>
        <div v-if="releaseChoices.length" class="runtime-package">
          <label for="runtime-release">{{ t('proton.manager.available') }}</label>
          <div class="runtime-actions">
            <select id="runtime-release" v-model="releaseId" class="select" :disabled="working || tracked">
              <option value="" disabled>{{ t('proton.family.chooseRemote') }}</option>
              <option v-for="release in releaseChoices" :key="release.id" :value="release.id">
                {{ release.family }} · {{ release.version }} · {{ release.arch }} · {{ formatBytes(release.size) }}
                {{ release.prerelease ? ` · ${t('proton.family.prerelease')}` : '' }}
              </option>
            </select>
            <ElButton type="primary" :disabled="!selectedRelease || working || tracked" @click="downloadProton">
              {{ t('onboarding.runtime.protonDownload') }}
            </ElButton>
          </div>
        </div>
      </section>

      <section v-if="umu !== 'available'">
        <h2>UMU</h2>
        <p>{{ t('onboarding.runtime.umuInstall') }}</p>
      </section>
    </template>

    <section v-if="task || taskError" class="runtime-task">
      <!-- 稍后配置时仍显示已提交的真实任务；只隐藏会启动新传输的动作。 -->
      <p v-if="task && progress" role="status"><bdi>{{ task.name }}</bdi> · {{ progress.label }}</p>
      <p v-if="progress?.detail">{{ progress.detail }}</p>
      <progress v-if="progress?.percent !== undefined" class="progress progress-primary" :aria-label="task?.name"
        :value="progress.percent" max="100" />
      <p v-if="task?.error" class="runtime-error">{{ t(task.error) }}</p>
      <p v-if="taskError" class="runtime-error" role="alert">{{ t(taskError) }}</p>
      <div class="runtime-actions">
        <ElButton v-if="taskError && tracked" :disabled="pending" @click="refreshTask">{{ t('download.action.retry') }}</ElButton>
        <ElButton v-if="!deferred && task?.actions?.includes('resume')" :disabled="pending" @click="resume">{{ t('download.action.resume') }}</ElButton>
      </div>
    </section>
  </div>
</template>

<style scoped src="./documentStep.css"></style>
<style scoped>
/* 徽章不继承设置页作用域，颜色仍随引导所在窗口的明暗偏好切换。 */
.runtime-step {
  --color-primary: var(--focus);
  --color-base-100: var(--surface);
  --color-base-300: var(--surface-border);
  --color-success: light-dark(#1d6b3a, #7fd69c);
  --color-warning: light-dark(#8a4a06, #ffb766);
  --color-error: light-dark(#942e23, #ffb1a7);
  --radius-field: 0.375rem;
}
.runtime-step section { margin-block-start: 1.25rem; }
.runtime-step h2 { margin: 0; font-size: 1rem; }
.runtime-step p { color: var(--muted); }
.runtime-step .runtime-status { color: var(--text); font-weight: 600; }
.runtime-step .runtime-error { color: var(--color-error, var(--text)); overflow-wrap: anywhere; }
/* 只需三列：给英文状态留换行空间，而不是套文档版本和操作列的固定宽度。 */
.document-table .table thead th:first-child { width: 24%; }
.document-table .table thead th:last-child { width: clamp(6.5rem, 15cqw, 9rem); }
.runtime-step .badge { display: inline-block; height: auto; max-width: 100%; text-align: end; white-space: normal; }
.runtime-entries { margin: 0.375rem 0 0; padding-inline-start: 1rem; }
.runtime-mode { margin: 0; padding: 0; border: 0; }
.runtime-mode legend, .runtime-package label { display: block; margin-block-end: 0.375rem; font-weight: 600; }
.runtime-package { margin-block-start: 0.75rem; }
.runtime-actions { display: flex; flex-wrap: wrap; align-items: start; gap: 0.5rem; }
.runtime-actions .el-button { margin-inline-start: 0; max-inline-size: 100%; height: auto; min-height: 2rem; white-space: normal; }
.runtime-actions .el-button--primary {
  --el-button-text-color: var(--canvas);
  --el-button-hover-bg-color: var(--focus);
  --el-button-hover-text-color: var(--canvas);
  --el-button-hover-border-color: var(--focus);
  --el-button-disabled-bg-color: var(--sidebar);
  --el-button-disabled-border-color: var(--surface-border);
  --el-button-disabled-text-color: var(--muted);
}
.runtime-actions .select { inline-size: min(100%, 24rem); }
.runtime-step .progress { display: block; max-inline-size: 24rem; margin-block: 0.5rem; }
</style>
