<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/table.css'
import { ElButton } from 'element-plus/es/components/button/index'
import 'element-plus/es/components/button/style/css'
import type { SystemDependencies, SystemInfo } from '@/desktop/bridge'

// 向导只保留阶段与告警数，主机详情跟随本页，不写入设置或数据库。
// 尚未检查或正在检查时，告警数为零只表示这次还没有结果。
type Report = { state: 'idle' | 'checking' | 'complete' | 'partial' | 'failed', warnings: number }
type Status = SystemDependencies[string] | 'observed' | 'partial' | 'readFailed'
type Check = { label: string, status: Status }
const emit = defineEmits<{ report: [result: Report] }>()
const t = useUiText()
// 网页预览不从浏览器信息推断 Linux、驱动或命令是否可用。
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const canCheck = typeof desktop?.systemInfo === 'function' || typeof desktop?.systemDependencies === 'function'
const system = shallowRef<SystemInfo | null>(null)
const dependencies = shallowRef<SystemDependencies | null>(null)
const report = shallowRef<Report>({ state: 'idle', warnings: 0 })

// 宿主只确认这些命令和会话探测的范围，找到安装线索并不等于检查通过。
const launchTools = { umu: 'umu-run', systemdRun: 'systemd-run', systemctl: 'systemctl', systemdUser: 'systemd --user', cgroup: 'cgroup v2' }
const optionalTools = { bwrap: 'bubblewrap (bwrap)', gamemode: 'GameMode (gamemoderun)', mangohud: 'MangoHud', gamescope: 'Gamescope' }
// Electron 的自证结果不纳入统计，否则宿主探测全部失败时仍会显示“部分结果”。
const badges = {
  idle: { label: 'onboarding.environment.state.idle', tone: 'badge-neutral' },
  checking: { label: 'settings.system.checking', tone: 'badge-info' },
  observed: { label: 'onboarding.environment.observed', tone: 'badge-success' },
  available: { label: 'settings.dependencies.available', tone: 'badge-success' },
  unavailable: { label: 'settings.dependencies.unavailable', tone: 'badge-warning' },
  unknown: { label: 'settings.dependencies.unknown', tone: 'badge-neutral' },
  present: { label: 'settings.dependencies.present', tone: 'badge-warning' },
  partial: { label: 'onboarding.environment.rowPartial', tone: 'badge-warning' },
  readFailed: { label: 'onboarding.environment.readFailed', tone: 'badge-error' },
}

function badge(status: Status) {
  // 尚未读取与检查后无法验证是两种状态，按当前探测阶段区分。
  const { state } = report.value
  return badges[state === 'idle' || state === 'checking' ? state : status]
}

function hostFact(key: string, fields: (string | null | undefined)[], missing: Status) {
  const values = fields.filter((field): field is string => Boolean(field))
  // 内核和 CPU 架构可以独立读到，不用缺失的发行版或处理器型号抹去这些结果。
  const status = values.length === fields.length ? 'observed' : values.length ? 'partial' : missing
  return { label: t(key), values, status }
}

function graphicsDevices(native: SystemInfo['native'] | undefined, missing: Status) {
  // 同一主机可能有多个驱动实现；设备枚举不能说明某个游戏会使用哪张显卡。
  const devices = native?.gpus.map(gpu => ({
    name: gpu.kind === 'cpu' ? `${gpu.name} (${t('settings.system.gpuSoftware')})` : gpu.name,
    driver: [gpu.provider, gpu.driver, gpu.driverVersion, gpu.kernelDriver, gpu.kernelVersion].filter(Boolean).join(' · '),
  })) ?? []
  // 仅有 GPU 名称也要保留；sysfs 枚举结果不保证驱动已识别。
  const values = devices.map(({ name, driver }) => `${name} — ${driver || t('settings.system.noDriverDetails')}`)
  const status = !devices.length ? missing : devices.some(device => !device.driver) ? 'partial' : 'observed'
  return { label: t('settings.system.devices'), values, status }
}

const hostChecks = computed(() => {
  const info = system.value
  const native = info?.native
  // 原生助手和 OpenGL 查询各有错误回执，成功的宿主字段仍可使用。
  const hostMissing = info ? 'unknown' : 'readFailed'
  const nativeMissing = info?.probeErrors?.native ? 'readFailed' : hostMissing
  const glMissing = info?.probeErrors?.gl ? 'readFailed' : hostMissing
  // 主进程返回总物理内存的字节数，不是渲染进程的可用内存。
  const memory = info && info.memory > 0 ? `${(info.memory / 2 ** 30).toFixed(1)} GiB` : null
  return [
    hostFact('settings.system.operatingSystem', [native?.distribution, info?.kernel], nativeMissing),
    hostFact('onboarding.environment.cpuMemory', [info?.cpu, info?.arch, memory], hostMissing),
    hostFact('settings.system.displayServer', [native?.display], nativeMissing),
    hostFact('onboarding.environment.currentRenderer', [info?.gl?.renderer, info?.gl?.version], glMissing),
    graphicsDevices(native, nativeMissing),
  ]
})

function toolChecks(tools: Record<string, string>): Check[] {
  const snapshot = dependencies.value
  // 助手有时只返回“未验证”；仅桥拒绝读取或返回空回执时标为读取失败。
  return Object.entries(tools).map(([key, label]) => ({ label, status: snapshot ? snapshot[key] ?? 'unknown' : 'readFailed' }))
}

const dependencyGroups = computed(() => {
  const info = system.value
  const missing = !info || info.probeErrors?.native ? 'readFailed' : 'unknown'
  // 两种 ABI 使用独立证据，不能从 Vulkan Loader 版本或另一侧的结果推断。
  const vulkan: Check[] = ([32, 64] as const).map(bits => ({
    label: t('onboarding.environment.vulkanAbi', { bits }),
    status: info?.native?.[`vulkan${bits}`] ?? missing,
  }))
  return [
    { title: 'onboarding.environment.launchChecks', checks: [...vulkan, ...toolChecks(launchTools)] },
    { title: 'onboarding.environment.optionalTools', checks: toolChecks(optionalTools) },
  ]
})

function publish(state: Report['state'], warnings = 0) {
  const result = { state, warnings }
  report.value = result
  emit('report', result)
}

function publishResult() {
  const statuses = [...hostChecks.value, ...dependencyGroups.value.flatMap(group => group.checks)].map(check => check.status)
  // 告警按表格行计数，报告页不需要重新解释字段或工具分组。
  const warnings = statuses.filter(status => status !== 'available' && status !== 'observed').length
  if (statuses.every(status => status === 'unknown' || status === 'readFailed')) return publish('failed', warnings)
  // 已确认缺失的是有效检测结果，只有证据不足或读取失败才属于部分结果。
  const complete = statuses.every(status => status === 'available' || status === 'observed' || status === 'unavailable')
  publish(complete ? 'complete' : 'partial', warnings)
}

async function readProbe<T>(read: () => Promise<T | null> | undefined) {
  // 并行探测的两路回执独立：一路拒绝不能丢弃另一路的成功结果。
  try { return await read() ?? null } catch { return null }
}

async function checkEnvironment() {
  if (!canCheck || report.value.state === 'checking') return
  // 先同步通知向导禁止继续；重新检查时不把上一次结果误当作当前结果。
  publish('checking')
  system.value = null
  dependencies.value = null
  // 等两路探测都结束才更新父向导，避免用半次检测结果进入确认页。
  const [host, tools] = await Promise.all([
    readProbe(() => desktop?.systemInfo?.()),
    readProbe(() => desktop?.systemDependencies?.()),
  ])
  system.value = host
  dependencies.value = tools
  publishResult()
}

// 首次进入只发布初始状态；返回本页时父向导保留同一个实例。
onMounted(() => publish('idle'))
</script>

<template>
  <div class="document-step environment-step">
    <header>
      <h1 id="environment-heading">{{ t('onboarding.steps.system') }}</h1>
      <p>{{ t('onboarding.environment.description') }}</p>
    </header>

    <div class="environment-controls">
      <p role="status">
        {{ t(`onboarding.environment.state.${report.state}`) }}
        <span v-if="report.warnings"> · {{ t('onboarding.environment.warningCount', { count: report.warnings }) }}</span>
      </p>
      <ElButton :type="report.state === 'idle' ? 'primary' : 'default'" :loading="report.state === 'checking'"
        :disabled="!canCheck || report.state === 'checking'" @click="checkEnvironment">
        {{ t(report.state === 'idle' ? 'onboarding.environment.start' : report.state === 'checking' ? 'settings.system.checking' : 'settings.system.refresh') }}
      </ElButton>
    </div>
    <p v-if="!canCheck || report.warnings" class="alert alert-soft environment-note" :class="canCheck ? 'alert-warning' : 'alert-info'">
      {{ t(canCheck ? 'onboarding.environment.continueWithWarnings' : 'settings.system.desktopOnly') }}
    </p>

    <div class="environment-table" :aria-busy="report.state === 'checking'">
      <table class="table" :aria-label="t('settings.system.hostSession')">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.environment.item') }}</th>
            <th scope="col">{{ t('onboarding.environment.result') }}</th>
            <th scope="col">{{ t('onboarding.environment.status') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="check in hostChecks" :key="check.label">
            <th scope="row">{{ check.label }}</th>
            <td>
              <ul v-if="check.values.length" class="host-values">
                <li v-for="(value, index) in check.values" :key="index"><bdi>{{ value }}</bdi></li>
              </ul>
              <span v-else aria-hidden="true">—</span>
            </td>
            <td><span class="badge badge-sm badge-soft" :class="badge(check.status).tone">{{ t(badge(check.status).label) }}</span></td>
          </tr>
        </tbody>
      </table>
    </div>

    <h2 id="environment-dependencies">{{ t('settings.dependencies.title') }}</h2>
    <div class="environment-table" :aria-busy="report.state === 'checking'">
      <table class="table" aria-labelledby="environment-dependencies">
        <thead>
          <tr>
            <th scope="col">{{ t('onboarding.environment.item') }}</th>
            <th scope="col">{{ t('onboarding.environment.status') }}</th>
          </tr>
        </thead>
        <tbody v-for="group in dependencyGroups" :key="group.title">
          <!-- 每个状态对应一项，不把某个已验证的可选工具当成整个组可用。 -->
          <tr class="environment-group"><th scope="rowgroup" colspan="2">{{ t(group.title) }}</th></tr>
          <tr v-for="check in group.checks" :key="check.label">
            <th scope="row">{{ check.label }}</th>
            <td><span class="badge badge-sm badge-soft" :class="badge(check.status).tone">{{ t(badge(check.status).label) }}</span></td>
          </tr>
        </tbody>
      </table>
    </div>
    <p class="environment-scope">{{ t('onboarding.environment.scope') }}</p>
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped>
.environment-step {
  --color-neutral: var(--muted);
  --color-info: light-dark(#0864ac, #6cb4ff);
  --color-success: light-dark(#1d6b3a, #7fd69c);
  --color-warning: light-dark(#8a4a06, #ffb766);
  --color-error: light-dark(#942e23, #ffb1a7);
  --radius-selector: 0.375rem;
  --size-selector: 0.25rem;
}
/* 重检按钮复用向导表面色，避免 Element Plus 的浅色悬浮背景盖住文字。 */
.environment-controls :deep(.el-button) {
  --el-button-border-color: var(--surface-border);
  --el-button-hover-bg-color: var(--sidebar);
  --el-button-hover-border-color: var(--focus);
}
.environment-controls :deep(.el-button--primary) {
  --el-button-text-color: var(--canvas);
  --el-button-hover-bg-color: var(--focus);
  --el-button-hover-text-color: var(--canvas);
}
/* 正文由向导滚动；长驱动名称和状态只在各自的栏内折行。 */
.environment-controls { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 0.5rem 1rem; margin-block-end: 0.75rem; }
.environment-controls p, .host-values { margin: 0; }
.environment-controls p, .environment-scope { color: var(--muted); }
.environment-note { display: block; margin: 0 0 0.75rem; padding: 0.625rem 0.875rem; }
.environment-table { border: 1px solid var(--surface-border); border-radius: var(--radius-box); overflow: hidden; }
/* 状态栏可容纳两行文字，不挤掉窄窗口里的系统报告。 */
.environment-table .table thead th:last-child { width: clamp(6.25rem, 22cqi, 9rem); }
.environment-table .table tr > :last-child:not([colspan]) { text-align: end; }
.environment-table .table thead th:first-child:not(:nth-last-child(2)) { width: 30%; }
.environment-table .table tbody:not(:last-child) tr:last-child { border-block-end: 1px solid var(--surface-border); }
.environment-group { background: var(--sidebar); color: var(--muted); }
.badge { min-height: 1.375rem; height: auto; max-inline-size: 100%; padding-block: 0.125rem; white-space: normal; text-align: center; }
.host-values { list-style: none; padding: 0; }
h2 { margin: 1.5rem 0 0.75rem; font-size: 1rem; }
.environment-scope { margin-block-end: 0; }
</style>
