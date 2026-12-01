import { vi } from 'vitest'
import type { DownloadJob, DownloadHistoryPage, LauncherInstallerDownloadJob, ProtonReply } from '@/desktop/bridge'
import { guidedGame } from '../games/fixtures'

type Downloads = NonNullable<Window['ssmt4Desktop']>['downloads']

// 列表和控制回执共享同一父任务号，页面翻页时不得将长编号转为数字。
export function job(jobId: string, name: string, phase: DownloadJob['phase']) {
  // 默认未知总量和剩余时长，只有下载快照明确提供时才覆盖。
  return {
    jobId, name, phase, kind: 'proton', releaseId: `release-${jobId}`, received: 0, total: null,
    bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null,
  } satisfies DownloadJob
}

// 新下载号与已登记安装号不同；绝对保存路径由宿主签发，不从游戏安装目录推算。
export function launcherInstallerJob(jobId: string, phase: DownloadJob['phase']): LauncherInstallerDownloadJob {
  const { gameId, installation } = guidedGame
  return { ...job(jobId, installation.prefixLauncher.name, phase), kind: 'launcherInstaller',
    releaseId: `${gameId}:${installation.jobId}:${'a'.repeat(64)}`, destinationPath: '/downloads/Orbit Desk/OrbitDeskSetup.exe' }
}

export function downloadsHost(active: DownloadJob[], items: DownloadJob[] = []) {
  const history: DownloadHistoryPage = { items, nextCursor: null, historyRevision: '1' }
  // 宿主首屏与尾页分别提供游标；变更确认后用同一数据源响应后台重读。
  const list = vi.fn(async (scope: 'active' | 'history', _cursor?: string): Promise<ProtonReply<DownloadHistoryPage>> => ({
    value: scope === 'active' ? { items: active, nextCursor: null, historyRevision: '1' } : { ...history },
  }))
  return {
    history,
    bridge: {
      // 控制回执由各场景独立签发，不用列表数据伪造成功。
      list, pause: vi.fn<Downloads['pause']>(), resume: vi.fn<Downloads['resume']>(), cancel: vi.fn<Downloads['cancel']>(),
      clearHistory: vi.fn<Downloads['clearHistory']>(), installerDetails: vi.fn<Downloads['installerDetails']>(),
    },
  }
}
