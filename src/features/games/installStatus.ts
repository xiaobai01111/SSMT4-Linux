import type { GameDownloadJob } from '../../desktop/bridge'

export interface GameReleaseChoice { channel: string, quality: string, version: string }

// 维护结果绑定安装代次；卸载后历史保留，不代表新安装也通过了校验。
export interface GameMaintenance {
  jobId: string, action: 'verify' | 'uninstall' | 'apply' | 'restore', phase: 'running' | 'complete' | 'failed' | 'interrupted'
  processedFiles?: number, verifiedFiles: number | null, error: string | null
  errorCode?: string
  operationId?: string
}

// 外部绑定独立于安装收据，没有可推断的版本或完整性结论。
export interface GameDirectoryImport {
  jobId: string, root: string, gameDir: string, prefix: string, entry: string, channel: string
  associated: boolean, state: 'ready' | 'offline' | 'changed' | 'missingEntry' | 'accessDenied' | 'runtimeMismatch' | 'unknown', windowsPath: string | null
  // 只有独立导入冻结了发行商启动器配置才为 true；C: 关联仍使用 associated。
  prefixLauncher: boolean
}

// 目标版本只在冻结后提供；验证成功也不证明其他画质或用户添加的文件。
export interface GameDirectoryUpdate {
  token: string, phase: 'checking' | 'ready' | 'applying' | 'interrupted' | 'complete' | 'failed'
  quality: string, version: string, downloadBytes: number, added: number, replaced: number, error?: string | null
  errorCode?: string | null
  operationId?: string
  // 瞬时快照与本轮令牌同生；只有下载阶段的主计数使用字节。
  progress?: {
    stage: 'scanning' | 'downloading' | 'rechecking' | 'writing' | 'verifying'
    completed: number, total: number, currentFile?: string, fileBytes?: number, fileSize?: number
  }
}
export interface GameDirectoryUpdatePage { items: { path: string, kind: 'add' | 'replace' }[], total: number }

// 非空结果属于同一登记代次；计数是已冻结的补件范围，不是下载完成回执。
export interface GameManagedRepair {
  jobId: string, token: string,
  phase: 'checking' | 'ready' | 'healthy' | 'publisherOnly' | 'insufficientEvidence' | 'applying' | 'interrupted' | 'failed' | 'complete' | 'cancelled',
  version?: string, missingFiles?: number, downloadBytes?: number, error?: string,
  progress?: GameDirectoryUpdate['progress']
}

export interface GameInstallStatus {
  gameId: string
  options: {
    folder: string, revision: string, releases: GameReleaseChoice[], default: GameReleaseChoice | null
    // 名称来自资源配置，按发布项的原始渠道和画质键查找。
    names?: { channels: Record<string, string>, qualities: Record<string, string> }
  } | null
  // 已登记但盘未挂载时保留实际路径，不能转回“未安装”再分配一个任务号。
  installed: {
    jobId: string, gameDir: string, prefix: string, online: boolean, channel: string, quality: string, version: string
    entryInPrefix?: true
    prefixLauncher?: { name: string, path: string, website: string } | null
  } | null
  // C: 关联可同时有启动器收据和外部正文，正文离线不改写启动器状态。
  imported: GameDirectoryImport | null
  externalUpdate: GameDirectoryUpdate | null
  repair?: GameManagedRepair | null
  importChannels: string[]
  job: GameDownloadJob | null
  pendingLocation: { gameDir: string, prefix: string } | null
  maintenance: GameMaintenance | null
  containerLogs: { directory: string, available: boolean } | null
  error: string | null
  operationId?: string
}
