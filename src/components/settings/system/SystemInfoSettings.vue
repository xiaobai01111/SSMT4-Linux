<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import 'daisyui/components/button.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/card.css'
import type { SystemInfo } from '@/desktop/bridge'
import AppIcon from '@/components/icons/AppIcon.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import SettingsPageSkeleton from '@/components/settings/shared/SettingsPageSkeleton.vue'
import SystemAdapterCard from '@/components/settings/system/SystemAdapterCard.vue'

const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const t = useUiText()
const report = shallowRef<SystemInfo>()
const busy = ref(false)
const failure = ref('')
const probeFailures = shallowRef<{ api: string, message: string }[]>([])
// 原生快照缺失不代表系统缺少驱动；两种 ABI 都保留独立的“未验证”状态。
const states = { available: 'settings.system.available', unavailable: 'settings.system.unavailable', unknown: 'settings.system.unverified' } as const
const tones = { available: 'badge-success', unavailable: 'badge-warning', unknown: 'badge-ghost' } as const
const abis = [{ key: 'vulkan32', bits: 32 }, { key: 'vulkan64', bits: 64 }] as const
const native = computed(() => report.value?.native)
const drivers = computed(() => abis.map(({ key, bits }) => {
  const status = native.value?.[key] ?? 'unknown'
  return { bits, state: states[status], tone: tones[status] }
}))
const deviceApis = computed(() => native.value?.gpus.filter(gpu => gpu.api) ?? [])
const deviceCount = computed(() => {
  const count = native.value?.gpus.length ?? 0
  return t(count === 1 ? 'settings.system.deviceCountOne' : 'settings.system.deviceCountMany', { count })
})
const glVersion = computed(() => {
  const raw = report.value?.gl?.version
  // 已知实现会将驱动发行版本追加到 GL_VERSION；其他格式保留原文，不猜测驱动。
  const split = raw?.match(/^(\d+(?:\.\d+)+)(?: \(([^()]+ [Pp]rofile)\))? ((?:Mesa|NVIDIA) .+)$/)
  return { api: split ? [split[1], split[2]].filter(Boolean).join(' ') : raw, driver: split?.[3] }
})

useFeedbackNotice(() => {
  const title = t('settings.system.title')
  if (!desktop) return { type: 'info', title, text: t('settings.system.desktopOnly'), persistent: true }
  if (failure.value || probeFailures.value.length) return {
    type: 'error', title,
    text: [
      failure.value ? t(failure.value) : '',
      failure.value && report.value ? t('settings.system.previousResults') : '',
      ...probeFailures.value.map(({ api, message }) => t(message, { api })),
    ].filter(Boolean).join('\n'),
    action: { label: t('settings.system.refresh'), run: refresh, disabled: () => busy.value },
  }
})

async function refresh() {
  if (!desktop || busy.value) return
  busy.value = true
  const notice = 'settings.system.checkFailed'
  try {
    const result = await desktop.systemInfo()
    if (!result) { failure.value = notice; return }
    report.value = result
    failure.value = ''
    // 每个探测独立返回失败回执，不丢弃仍可显示的主机或另一图形接口信息。
    probeFailures.value = Object.entries(result.probeErrors ?? {}).map(([phase, cause]) => ({
      api: phase === 'gl' ? 'OpenGL' : 'Vulkan',
      message: handledFailure('system_probe', cause, { notice: 'settings.system.apiCheckFailed', phase }),
    }))
  } catch (cause) {
    // 刷新失败时保留上次成功的快照，并明确标出它不是本次检测的结果。
    failure.value = handledFailure('system_probe', cause, notice)
  } finally {
    busy.value = false
  }
}
useInitialPageLoad(() => busy.value)
onMounted(refresh)
</script>

<template>
  <SettingsForm class="system-info" :title="t('settings.system.title')" :subtitle="t('settings.system.description')">
    <template #action>
      <button v-if="desktop" class="btn btn-ghost refresh" type="button" :disabled="busy" @click="refresh"><AppIcon name="refresh" />{{ t('settings.system.refresh') }}</button>
    </template>
    <p v-if="busy" :class="{ 'initial-loading-hint': !report }" role="status">{{ t('settings.system.checking') }}</p>
    <SettingsPageSkeleton v-if="!report && busy" inline :rows="2" />
    <template v-if="report">
      <section aria-labelledby="system-host">
        <h3 id="system-host">{{ t('settings.system.hostSession') }}</h3>
        <dl class="facts">
          <div class="fact">
            <span class="fact-icon"><AppIcon name="monitor" /></span>
            <div><dt>{{ t('settings.system.operatingSystem') }}</dt><dd>{{ native?.distribution ?? t('settings.system.unknown') }}</dd>
              <dd class="secondary" :title="t('settings.system.kernelVersion')"><bdi>{{ report.kernel }}</bdi></dd></div>
          </div>
          <div class="fact">
            <span class="fact-icon"><AppIcon name="cpu" /></span>
            <div><dt>{{ t('settings.system.processor') }}</dt><dd><bdi>{{ report.cpu?.replace(/\((?:R|TM)\)/gi, '') ?? t('settings.system.unknown') }}</bdi></dd>
              <dd class="secondary" :title="t('settings.system.cpuArchitecture')">{{ report.arch }}</dd></div>
          </div>
          <div class="fact">
            <span class="fact-icon"><AppIcon name="layers" /></span>
            <div><dt>{{ t('settings.system.memory') }}</dt><dd>{{ (report.memory / 2 ** 30).toFixed(1) }} GiB</dd></div>
          </div>
          <div class="fact">
            <span class="fact-icon"><AppIcon name="grid" /></span>
            <div><dt>{{ t('settings.system.displayServer') }}</dt><dd><bdi>{{ native?.display ?? t('settings.system.unknown') }}</bdi></dd></div>
          </div>
          <div class="fact">
            <span class="fact-icon"><AppIcon name="shield" /></span>
            <div><dt>{{ t('settings.system.rendererSandbox') }}</dt>
              <dd><span class="badge badge-soft" :class="desktop?.rendererSandboxed ? 'badge-success' : 'badge-warning'">{{ t(desktop?.rendererSandboxed ? 'settings.system.sandboxEnabled' : 'settings.system.sandboxDisabled') }}</span></dd></div>
          </div>
          <div class="fact">
            <span class="fact-icon"><AppIcon name="box" /></span>
            <div><dt>{{ t('settings.system.packaging') }}</dt><dd>{{ report.packaging ?? t('settings.system.noPackaging') }}</dd></div>
          </div>
        </dl>
      </section>
      <section aria-labelledby="system-graphics">
        <h3 id="system-graphics">{{ t('settings.system.graphics') }}</h3>
        <div class="graphics">
          <article class="card card-border runtime">
            <h4><span class="runtime-name"><span class="fact-icon"><AppIcon name="layers" /></span>OpenGL</span> <small v-if="report.gl">{{ report.gl.via }}</small></h4>
            <dl class="runtime-facts">
              <div><dt>{{ t('settings.system.openglVersion') }}</dt><dd class="version"><bdi>{{ glVersion.api ?? t('settings.system.unverified') }}</bdi></dd></div>
              <div v-if="report.gl"><dt>{{ t('settings.system.renderer') }}</dt><dd><bdi>{{ report.gl.renderer }}</bdi>
                <small v-if="report.gl.vendor && !report.gl.renderer.toLowerCase().includes(report.gl.vendor.toLowerCase())"> · {{ report.gl.vendor }}</small></dd></div>
              <div v-if="glVersion.driver"><dt>{{ t('settings.system.driverVersion') }}</dt><dd><bdi>{{ glVersion.driver }}</bdi></dd></div>
            </dl>
          </article>
          <article class="card card-border runtime">
            <h4><span class="runtime-name"><span class="fact-icon"><AppIcon name="cpu" /></span>Vulkan</span></h4>
            <dl class="runtime-facts">
              <div><dt>{{ t('settings.system.loaderVersion') }}</dt><dd class="version">{{ native?.vulkan ?? t('settings.system.unverified') }}</dd></div>
              <div><dt>{{ t('settings.system.driverAvailability') }}</dt><dd class="abi-list">
                <span v-for="driver in drivers" :key="driver.bits" class="badge badge-soft" :class="driver.tone">{{ t('settings.system.driverStatus', { bits: driver.bits, status: t(driver.state) }) }}</span>
              </dd></div>
              <div><dt>{{ t('settings.system.deviceVulkanApi') }}</dt>
                <dd v-for="gpu in deviceApis" :key="`${gpu.pci}:${gpu.name}:${gpu.driver}`"><bdi>{{ gpu.name }}</bdi>: {{ gpu.api }}</dd>
                <dd v-if="!deviceApis.length">{{ t('settings.system.unverified') }}</dd>
              </div>
            </dl>
          </article>
        </div>
      </section>
      <section aria-labelledby="system-devices">
        <h3 id="system-devices">{{ t('settings.system.devices') }} <small v-if="native">{{ deviceCount }}</small></h3>
        <p v-if="!native?.gpus.length" class="note">{{ t('settings.system.noDevices') }}</p>
        <div v-else class="adapters">
          <!-- 同一 PCI 插槽可能由多个 ICD 报告，每次刷新完整替换只读快照。 -->
          <SystemAdapterCard v-for="(gpu, index) in native.gpus" :key="index" :gpu="gpu" />
        </div>
      </section>
    </template>
  </SettingsForm>
</template>

<style scoped>
.system-info {
  --panel-border: light-dark(#d4d5d7, #363636);
  --divider: light-dark(#e8e8e9, #252525);
  --appearance-muted: light-dark(#565961, #b8b8ba);
  --color-base-content: var(--text);
  --color-success: light-dark(#1f7a45, #7fd49f);
  --color-warning: light-dark(#914309, #ffac65);
  --tile: light-dark(#fbfbfc, #1a1c1e);
  --inset: clamp(0.85rem, 1.6cqi, 1.4rem);
  gap: clamp(1.5rem, 2.4vw, 2.25rem);
  padding: clamp(1.25rem, 2.1vw, 2.25rem);
  border: 1px solid var(--panel-border);
  border-radius: 1.25rem;
  overflow-wrap: anywhere;
}
.system-info > :deep(header) { padding-block-end: clamp(1rem, 2cqi, 1.75rem); border-color: var(--divider); }
.system-info :deep(#settings-page-heading) { font-size: clamp(1.55rem, 2.2cqi, 1.875rem); font-weight: 600; }
.refresh { padding-inline: 0.6rem; border: 0; color: inherit; background: transparent; box-shadow: none; font-size: 1rem; font-weight: 500; }
.refresh:hover:not(:disabled) { background: var(--hover); }
.refresh:disabled { color: var(--appearance-muted); }
.refresh svg { width: 1.125rem; height: 1.125rem; }
h3, h4, dl, dd, p { margin: 0; }
h3 {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  margin-block-end: 1rem;
  font-size: clamp(1.16rem, 1.65cqi, 1.375rem);
  font-weight: 600;
}
h3::before { content: ''; inline-size: 0.25rem; block-size: 1.125em; border-radius: 1rem; background: var(--appearance-accent); }
h3 small { margin-inline-start: 0.25rem; }
dt, small, .secondary, .note { color: var(--appearance-muted); font-size: 0.9375rem; font-weight: 400; }
dt { margin-block-end: 0.25rem; font-size: 0.875rem; }
.facts { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 0.875rem; }
.fact, .runtime, .adapters :deep(.adapter) {
  border: 1px solid var(--panel-border);
  border-radius: 0.95rem;
  background: var(--tile);
}
.fact { display: flex; align-items: flex-start; gap: 0.875rem; min-inline-size: 0; padding: 1rem var(--inset); }
.fact > div { min-inline-size: 0; }
.fact dd { font-size: 1.0625rem; font-weight: 600; line-height: 1.5; }
.fact .secondary { margin-block-start: 0.125rem; font-size: 0.875rem; font-weight: 400; }
.fact-icon {
  display: grid;
  flex: none;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  border-radius: 0.7rem;
  background: color-mix(in srgb, var(--appearance-accent) 15%, transparent);
  color: var(--appearance-accent);
}
.fact-icon svg { inline-size: 1.25rem; block-size: 1.25rem; }
.graphics { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.875rem; }
.runtime { padding: var(--inset); }
h4 { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 0.5rem 1rem; font-size: 1.1875rem; font-weight: 600; }
.runtime-name { display: flex; align-items: center; gap: 0.75rem; }
.runtime-facts { display: grid; margin-block-start: 1rem; padding-block-start: 1rem; border-block-start: 1px solid var(--divider); gap: 1rem; }
.runtime-facts dd, .session dd { line-height: 1.5; }
.version { font-size: 1.125rem; font-weight: 600; }
.abi-list { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; }
.abi-list .badge { height: 1.75rem; padding-inline: 0.7rem; font-size: 0.875rem; }
.adapters { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 20rem), 1fr)); gap: 0.875rem; }
@container (max-width: 37rem) {
  .graphics { grid-template-columns: 1fr; }
  .facts { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@container (max-width: 23rem) {
  .facts { grid-template-columns: 1fr; }
}
</style>
