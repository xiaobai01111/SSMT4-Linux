<script setup lang="ts">
import { downloadKindLabel, type DownloadJob } from '@/desktop/bridge'
import { formatBytes } from '@/features/downloads/jobs'

const props = defineProps<{ job?: DownloadJob }>()
const t = useUiText()
const seconds = 60
const end = ref(0)
type Sample = { network: number | null, disk: number | null }
const samples = shallowReactive(new Map<number, Sample>())
const network = computed(() => props.job?.phase === 'downloading' && !props.job.installProgress ? props.job.bytesPerSecond : null)
const disk = computed(() => props.job?.diskWriteBytesPerSecond ?? null)
// 每秒保留两条独立观测的峰值，空白表示这段时间没有对应的计量。
watch(() => props.job, () => {
  const now = Math.floor(performance.now() / 1000)
  end.value = now
  for (const time of samples.keys()) {
    if (time > now - seconds) break
    samples.delete(time)
  }
  const previous = samples.get(now)
  samples.set(now, {
    network: maximum(previous?.network, network.value),
    disk: maximum(previous?.disk, disk.value)
  })
}, { immediate: true })
function maximum(previous: number | null | undefined, current: number | null) {
  return current === null ? previous ?? null : Math.max(previous ?? 0, current)
}
function observedPeak(key: keyof Sample) {
  let peak: number | null = null
  for (const sample of samples.values()) peak = maximum(peak, sample[key])
  return peak
}
const networkPeak = computed(() => observedPeak('network'))
const diskPeak = computed(() => observedPeak('disk'))
// 共用一个纵轴，便于在边下载边写盘时比较两种速度。
const scale = computed(() => Math.max(1, networkPeak.value ?? 0, diskPeak.value ?? 0))
function rate(value: number | null) {
  return value === null ? '—' : `${formatBytes(value)}/s`
}
</script>

<template>
  <section class="activity" :aria-label="job?.name || t('download.activity.noRunning')">
    <div class="plot">
      <div class="identity">
        <h2><bdi>{{ job?.name || t('download.activity.waiting') }}</bdi></h2>
        <p>{{ job ? downloadKindLabel(job.kind, t) : t('download.activity.startHint') }}</p>
      </div>
      <figure>
        <figcaption>{{ t('download.activity.recentRates', { seconds }) }}</figcaption>
        <svg viewBox="0 0 60 100" preserveAspectRatio="none" aria-hidden="true" focusable="false">
          <g v-for="[time, sample] in samples" :key="time">
            <rect v-if="sample.network" :x="59 - (end - time)" :y="100 - sample.network / scale * 96"
              width="0.46" :height="sample.network / scale * 96" />
            <rect v-if="sample.disk" class="disk" :x="59.46 - (end - time)" :y="100 - sample.disk / scale * 96"
              width="0.46" :height="sample.disk / scale * 96" />
          </g>
        </svg>
      </figure>
    </div>
    <div class="readout">
      <dl>
        <div><dt>{{ t('download.activity.networkRate') }}</dt><dd>{{ rate(network) }}</dd></div>
        <div class="disk"><dt>{{ t('download.activity.diskRate') }}</dt><dd>{{ rate(disk) }}</dd></div>
        <div><dt>{{ t('download.activity.networkPeak') }}</dt><dd>{{ rate(networkPeak) }}</dd></div>
        <div class="disk"><dt>{{ t('download.activity.diskPeak') }}</dt><dd>{{ rate(diskPeak) }}</dd></div>
      </dl>
      <slot><p class="idle">{{ t('download.activity.noRunning') }}</p></slot>
    </div>
  </section>
</template>

<style scoped>
.activity { display: grid; grid-template-columns: minmax(0, 1fr) clamp(20rem, 28vw, 29rem); border-block-end: 1px solid var(--edge); }
.plot { position: relative; isolation: isolate; display: flex; flex-direction: column; justify-content: space-between; min-inline-size: 0; min-height: 13rem; padding: 1.25rem var(--gutter); overflow: hidden; background: linear-gradient(110deg, var(--plot-tint), transparent); }
.identity { position: relative; z-index: 1; align-self: start; }
h2 { margin: 0; font-size: clamp(1.3rem, 2vw, 1.8rem); font-weight: 650; line-height: 1.25; overflow-wrap: anywhere; }
p { margin: 0.25rem 0 0; color: var(--muted); font-size: 0.85rem; }
figure { margin: 1rem 0 0; }
figcaption, dt { color: var(--muted); font-size: 0.75rem; letter-spacing: 0.035em; }
figcaption { position: relative; z-index: 1; width: fit-content; background: var(--panel); border-radius: 0.2rem; padding: 0.12rem 0.4rem; }
svg { position: absolute; z-index: -1; inset: auto 0 0; width: 100%; height: 62%; border-bottom: 1px solid var(--network); background: repeating-linear-gradient(to top, var(--edge) 0 1px, transparent 1px 25%); }
.disk dd { color: var(--installed); }
rect.disk { fill: var(--installed); }
rect { fill: var(--network); opacity: 0.78; }
.readout { min-inline-size: 0; padding: 1.25rem var(--gutter); background: var(--panel); border-inline-start: 1px solid var(--edge); }
dl { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.75rem; margin: 0 0 1rem; }
dd { margin: 0.2rem 0 0; color: var(--network); font-weight: 650; font-size: 1rem; font-variant-numeric: tabular-nums; }
.idle { border-block-start: 1px solid var(--edge); padding-block-start: 0.8rem; }
@media (max-width: 44rem) {
  .activity { grid-template-columns: minmax(0, 1fr); }
  .plot { min-height: 8.5rem; }
  .readout { border-inline-start: 0; }
}
</style>
