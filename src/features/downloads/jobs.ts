import type { UiTranslator } from '@/composables/useUiText'
import type { DownloadJob, GameInstallProgress } from '@/desktop/bridge'
import type { ProgressContent } from '@/features/feedback/notifications'

// 安装边界只取宿主阶段；不通过字节数推断何时可以发布或取消。
export const installSteps = ['verifying', 'extracting', 'publishing'] as const
export const jobPhaseLabels = {
  queued: 'download.progress.queued', downloading: 'download.progress.downloading', pausing: 'download.progress.pausing', paused: 'download.progress.paused', cancelling: 'download.progress.cancelling',
  resolving: 'download.progress.resolving', awaiting_installer: 'download.progress.awaitingInstaller', running_installer: 'download.progress.runningInstaller',
  verifying: 'download.progress.verifying', extracting: 'download.progress.extracting', publishing: 'download.progress.publishing',
  complete: 'download.progress.complete', failed: 'download.progress.failed', cancelled: 'download.progress.cancelled',
} satisfies Record<DownloadJob['phase'], string>

export function jobPhaseKey(job: DownloadJob) {
  // 资源包写入本地库后仍需手动部署到游戏。
  if (job.kind === 'remoteMod' && job.phase === 'complete') return 'download.remoteMod.imported'
  if (job.kind === 'launcherInstaller' && (job.phase === 'complete' || job.phase === 'failed')) return `download.launcherInstaller.${job.phase}`
  return job.kind === 'migoto' && job.phase === 'complete' ? 'migoto.download.complete' : jobPhaseLabels[job.phase]
}

// 暂停仍是活动任务，继续与历史重装的身份不同。
export function activeDownloadJob(job: DownloadJob) {
  return job.phase !== 'complete' && job.phase !== 'failed' && job.phase !== 'cancelled'
}

// 暂停后仍可展示真实检查点；安装阶段不把归档长度当作安装进度。
export function downloadPercent(job: DownloadJob): number | undefined {
  if (!['downloading', 'paused', 'pausing', 'cancelling'].includes(job.phase)) return undefined
  if (job.total === null || job.total <= 0) return undefined
  return Math.max(0, Math.min(100, Math.floor(job.received * 100 / job.total)))
}

const installLabels = {
  assembling: 'download.progress.assembling', verifyingMedia: 'download.progress.verifyingMedia', checkingMedia: 'download.progress.checkingMedia',
  extracting: 'download.progress.extracting', syncing: 'download.progress.syncing', indexing: 'download.progress.indexing', hashing: 'download.progress.hashing',
} satisfies Record<GameInstallProgress['stage'], string>

function installationProgress(p: GameInstallProgress, t: UiTranslator) {
  const done = p.entries.toLocaleString()
  const parts = [p.totalEntries === null ? t('download.progress.processedCount', { n: done })
    : t('download.progress.processedTotal', { done, total: p.totalEntries.toLocaleString() })]
  if (p.totalBytes !== null) parts.push(`${formatBytes(p.bytes)} / ${formatBytes(p.totalBytes)}`)
  parts.push(t('download.progress.elapsed', { time: formatDownloadDuration(Math.floor(p.elapsedMs / 1000)) }))
  // 优先展示本阶段字节比例；只核对元数据时，条目才是有意义的工作量。
  const percent = p.totalBytes ? Math.floor(100 * p.bytes / p.totalBytes)
    : p.totalEntries ? Math.floor(100 * p.entries / p.totalEntries) : undefined
  return { label: t(installLabels[p.stage]), detail: parts.join(' · '), percent }
}

// 通知只朗读阶段，动态字节和条目数留在可查看的细节里。
export function jobProgress(job: DownloadJob, t: UiTranslator): ProgressContent {
  if (job.installProgress) return installationProgress(job.installProgress, t)
  const label = t(jobPhaseKey(job))
  if (job.phase === 'extracting' && job.processedEntries !== null) {
    return { label, detail: t('download.progress.processedCount', { n: job.processedEntries.toLocaleString() }) }
  }
  if (job.phase !== 'downloading' && job.phase !== 'paused') return { label }
  const received = formatBytes(job.received)
  // 总量未知时只列收到的有效字节；不以零代替缺失的估计。
  const detail = job.total === null ? received : `${received} / ${formatBytes(job.total)}`
  return { label, detail, percent: downloadPercent(job) }
}

// 小任务与限速下载也要能识别进展，避免所有不足 1 MiB 的数字被舍为零。
export function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`
  const units = ['KiB', 'MiB', 'GiB', 'TiB']
  const scale = Math.min(units.length, Math.floor(Math.log2(bytes) / 10))
  return (bytes / 1024 ** scale).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' ' + units[scale - 1]
}

// 按时长拆分，小时可超过 24，分钟和秒各自补足两位。
export function formatDownloadDuration(seconds: number) {
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor(seconds / 60) % 60
  return [hours, minutes, seconds % 60].map(value => String(value).padStart(2, '0')).join(':')
}
