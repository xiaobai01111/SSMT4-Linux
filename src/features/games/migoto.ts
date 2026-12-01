import type { GameInstallStatus } from './install-status'

// 在线启动器只证明能运行官方程序，不为未登记的正文授予模组资格。
export function migotoTargetIssue(
  installed: GameInstallStatus['installed'] | undefined,
  imported: GameInstallStatus['imported'] | undefined,
  importerTaskId?: string,
) {
  if (installed?.online) {
    if (!installed.entryInPrefix) return
    if (imported?.associated && imported.jobId === installed.jobId && imported.state === 'ready' && imported.entry.trim()) return
    return 'game.launch.publisherBodyRequired'
  }
  // 独立导入的来源和模组工作区也必须属于同一个任务。
  if (!installed && imported?.state === 'ready' && !imported.associated && imported.jobId === importerTaskId) return
  return 'game.launch.migotoUnavailable'
}
