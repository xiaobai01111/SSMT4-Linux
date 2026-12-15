import type { VersionKind } from '../shared/downloads.ts'
import { versionLibraryForStorage, type VersionLibrary } from '../features/runtime/versionLibraries.ts'
import type { ResourceCheck, RuntimeUpdate, RuntimeUpdateAction } from './resourceUpdates'
export type { ResourceCheck } from './resourceUpdates'
import type { DownloadLimits } from '../shared/settings'
import type { CacheBridge } from '../features/storage/cache'
import type { GameDirectoryUpdatePage, GameInstallStatus, GameMaintenance } from '../features/games/installStatus'
import type { GameCaptureWarning } from '../shared/diagnostics/gameCaptureWarning'
import type { MigotoBridge, MigotoCheckResult, ModWorkspace } from '../features/mods/migoto'
import type { RemoteModBridge, RemoteModProvider } from '../features/mods/model'
import type { MetadataBridge } from './metadata'

export type { GameDirectoryImport, GameDirectoryUpdate, GameDirectoryUpdatePage, GameInstallStatus, GameMaintenance, GameReleaseChoice } from '../features/games/installStatus'
export type { MetadataAction, MetadataHistoryPage, MetadataHistoryRow, MetadataItem, MetadataRebuildSelection, MetadataSelection, MetadataStatus } from './metadata'

export type StorageKind = 'data' | 'config'
export type StorageCommand = ['read' | 'cancel' | 'restart'] | ['choose' | 'reset', StorageKind]
// 稳定代码用于选择本地化提示，error 仍保留宿主原文和诊断上下文。
export interface IpcFailureDetails {
  operationId?: string
  errorCode?: string
  errorParams?: Record<string, string | number>
}
export type IpcFailure = IpcFailureDetails & { error: string }
export interface OnboardingSnapshot { status: 'started' | 'completed', version: string }

export type GamePathKind = 'file' | 'directory'
// 只有用户确认选择才返回路径；系统故障和主动取消可在界面中分别提示。
export type GamePathReply = { status: 'selected', path: string } | { status: 'canceled' }
  | { status: 'unavailable', error?: string, operationId?: string }
export type GamePrefixAction = 'open-prefix' | 'backup-prefix' | 'rebuild-prefix'
type GameProfileReply<T> = { value: T } | IpcFailure
// 保存和快捷修改都回送事务中确认的档案，冲突也可能对应另一窗口已删除的空记录。
type GameProfileWrite = (id: string, json: string) => Promise<GameProfileReply<{ profile: unknown, conflict: boolean }>>
export type GameSession = { phase: 'idle' } | { phase: 'starting' | 'running' | 'stopping' | 'finishing', token: string }
type GameLaunchReply = { value: { completed: true, captureWarnings?: GameCaptureWarning[] } }
  | (IpcFailure & { captureWarnings?: GameCaptureWarning[] })

// 预览解析草稿，启动与前缀操作仅使用存储快照，不接受临时启动命令。
interface GameProfilesBridge {
  read: (id: string) => Promise<GameProfileReply<unknown>>
  runtimeTokens?: (id: string) => Promise<GameProfileReply<string[]>>
  importDraft: (id: string, source: string) => Promise<GameProfileReply<import('../features/games/profile').GameProfile>>
  save: GameProfileWrite
  patch: GameProfileWrite
  preview: (id: string, json: string) => Promise<GameProfileReply<{ command: string }>>
  loaderCheck: (id: string, json: string) => Promise<GameProfileReply<MigotoCheckResult>>
  paths: (id: string, json: string) => Promise<GameProfileReply<{ executable: string, cwd: string }>>
  launch: (id: string) => Promise<GameLaunchReply>
  launchPublisher: (id: string, jobId: string) => Promise<GameLaunchReply>
  session: (id: string) => Promise<GameProfileReply<GameSession>>
  stop: (id: string, token: string) => Promise<GameProfileReply<{ completed: true }>>
  prefix: (action: GamePrefixAction, id: string, path: string) => Promise<GameProfileReply<{ path: string }>>
}

export type ResourceAction = 'read' | 'edit' | 'check' | 'apply' | 'restore'
export type ResourceProgress = { total: number } | { current: string } | { finished: string, version: string | null }
export type VersionAction = 'read' | 'edit' | 'check' | 'check-preview' | 'open'
// 首页配置只保存资源 ID。图像、名称始终取自当前登记的游戏。
export interface HomeGames { ids: string[], selected: string | null }
export interface GameResource { id: string, name: string, revision: string, iconPath: string, backgroundPath: string, hasBackground: boolean }
// 只有检测到可用更新才授权打开已配置的发布页；仅发现标签不构成更新。
type ProgramRelease =
  | { status: 'update' | 'current' | 'local_newer' | 'unknown' | 'prerelease_only', tag: string, prerelease?: true, error?: never }
  | { status: 'unavailable' | 'preview_unsupported', tag?: never, prerelease?: never, error?: never }
  | { status?: never, tag?: never, prerelease?: never, error: string, operationId?: string }

export interface ProgramVersions {
  local: string
  build: string
  configuration: string
  worktree?: true
  includePrereleases?: true
  // 由宿主选择，未检测或来源为空时没有推荐项。
  recommendedIndex?: number
  sources: { name: string, release?: ProgramRelease }[]
}

export interface ProtonRelease { id: string, version: string, source: string, familyId?: string, published: string, prerelease?: boolean, arch: string, size: number }
export interface ProtonFamily {
  id: string, name: string, versions: ProtonRelease[], installable: boolean, error: string | null, operationId?: string, fetchedAt?: number | null
  // 旧版回执缺少附件操作时仍可浏览，不显示可提交状态。
  releaseActions?: Record<string, 'install' | 'blocked'>
}
export interface LocalProton {
  id: string, version: string, path: string, source: string, family: string
  // 来源与附件架构来自登记；外部安装及无证据的旧收据不推测这些值。
  familyId: string | null, arch: string | null, packageType: 'binary' | 'source' | 'unknown'
  managed: boolean, imported?: boolean, missing?: boolean, canRemove?: boolean
}
export interface ProtonImport { path: string, added: boolean }
export interface ProtonLibrary {
  directory: string, versions: LocalProton[], warnings: string[]
  releaseActions?: Record<string, 'installed' | 'blocked'>
}
export type { DownloadLimits }
export interface GameInstallProgress {
  stage: 'assembling' | 'checkingMedia' | 'verifyingMedia' | 'syncing' | 'extracting' | 'hashing' | 'indexing'
  entries: number
  totalEntries: number | null
  bytes: number
  totalBytes: number | null
  diskWriteBytesPerSecond?: number | null
  elapsedMs: number
}
// 完成表示已解包并发布；收到全部字节时安装可能仍在进行。
interface JobProgress {
  // jobId 始终是父任务号。一个游戏的所有资源与分卷都归到同一行。
  jobId: string
  // 已从展示历史移除的结算回执仍用于通知与幂等入队，不表示任务被删除。
  historyCleared?: true
  // 操作由宿主按最新阶段计算，旧回执缺省时仅展示进度。
  actions?: readonly (DownloadControl | 'reviewInstaller')[]
  name: string
  phase: 'queued' | 'downloading' | 'pausing' | 'paused' | 'cancelling' | 'verifying'
    | 'resolving' | 'extracting' | 'awaiting_installer' | 'running_installer' | 'publishing' | 'complete' | 'failed' | 'cancelled'
  // 归档有效字节不包含探测和重传；未知的总量与剩余时长保留为空。
  received: number
  total: number | null
  bytesPerSecond: number
  // 旧宿主或不可观测的外部向导省略速率。
  diskWriteBytesPerSecond?: number | null
  etaSeconds: number | null
  // 只有解包中的宿主能提供已处理条目数，重做解包可从零开始。
  processedEntries: number | null
  // 单项详情携带按发生顺序保存的阶段；分页列表只返回实时快照。
  stageHistory?: { phase: string, stage: string, startedMs: number, updatedMs: number,
    received: number | null, total: number | null, progress: (Partial<GameInstallProgress> & { writtenBytes?: number | null }) | null, error: string | null }[]
  installProgress?: GameInstallProgress
  error: string | null
}
export type GameDownloadJob = JobProgress & { kind: 'game', gameId: string, releaseId?: never, destinationPath?: never, remoteMod?: never }
export type LauncherInstallerDownloadJob = JobProgress & { kind: 'launcherInstaller', releaseId: string, destinationPath: string, gameId?: never, remoteMod?: never }
export interface RemoteModTarget {
  game: string, task: string, workspace: ModWorkspace, provider: RemoteModProvider, item: number, file: number
}
// 部分旧历史未登记工作区，无法定向刷新；releaseId 仍供旧客户端显示。
export type DownloadJob = GameDownloadJob | LauncherInstallerDownloadJob
  | (JobProgress & { kind: VersionKind | 'migoto', releaseId: string, gameId?: never, destinationPath?: never, remoteMod?: never })
  | (JobProgress & { kind: 'remoteMod', releaseId: string, remoteMod?: RemoteModTarget, gameId?: never, destinationPath?: never })

export interface GameRulesPreview {
  phase: 'ready' | 'applied' | 'applying' | 'restoring', revision: string
  bytes: string, blocked: boolean, paths: string[], launcher: string | null, steamDeck?: boolean
  launchEnvironment?: { key: string, value: string }[], launchEnvironmentError?: string
  rules: { action: 'disable' | 'install' | 'launcher' | 'middleware' | 'set_field' | 'replace_text' | 'steam_deck',
    path?: string, key_path?: (string | number)[], from?: unknown, to?: unknown }[]
}
export interface InstallerDetails {
  jobId: string, gameId: string, source: string, setup: string, sha256: string
  gameDir: string, prefix: string, windowsDir: string
  windowsPrefixEntry?: string
  runtimes: { key: string, path: string, name: string }[]
  unavailable: string | null
  unavailableCode?: string
}

// 正 i64 标识和游标均用十进制字符串传输，防止超过 JS 的精确整数范围。
export interface DownloadPage { items: DownloadJob[], nextCursor: string | null }
// 世代与本页在宿主同一快照中读取；清空后旧游标不能用于新世代。
export interface DownloadHistoryPage extends DownloadPage { historyRevision: string }
export type DownloadControl = 'pause' | 'resume' | 'cancel'
// 分页与控制只接收宿主分配的标识，页面不能传 URL、磁盘路径或套接字。
interface DownloadsBridge extends Record<DownloadControl | 'get', (jobId: string) => Promise<ProtonReply<DownloadJob>>> {
  enqueue: (kind: VersionKind, releaseId: string) => Promise<ProtonReply<DownloadJob>>
  enqueueLoaderRelease: (source: string, version: string) => Promise<ProtonReply<DownloadJob>>
  enqueueRemoteMod: (game: string, task: string, workspace: ModWorkspace, provider: RemoteModProvider, item: number, file: number, name: string, grant?: string) => Promise<ProtonReply<DownloadJob>>
  gameStatus: (gameId: string) => Promise<ProtonReply<GameInstallStatus>>
  // 空入口由宿主按明确的渠道解析；手填入口必须相对于选定根目录。
  bindGameDirectory: (gameId: string, root: string, channel: string, entry: string) => Promise<ProtonReply<{ ok: true }>>
  forgetGameDirectory: (gameId: string, jobId: string) => Promise<ProtonReply<{ ok: true }>>
  // 更新操作只引用导入代次、选择的画质和宿主冻结的计划；页面不能指定正文文件或来源。
  checkGameDirectoryUpdate: (gameId: string, jobId: string, quality: string) => Promise<ProtonReply<{ ok: true }>>
  applyGameDirectoryUpdate: (gameId: string, jobId: string, token: string) => Promise<ProtonReply<{ ok: true }>>
  gameDirectoryUpdateFiles: (gameId: string, jobId: string, token: string, offset: number) => Promise<ProtonReply<GameDirectoryUpdatePage>>
  repairPreview: (gameId: string, jobId: string) => Promise<ProtonReply<{ ok: true }>>
  repairApply: (gameId: string, jobId: string, token: string) => Promise<ProtonReply<{ ok: true }>>
  repairCancel: (gameId: string, jobId: string, token: string) => Promise<ProtonReply<{ ok: true }>>
  repairFiles: (gameId: string, jobId: string, token: string, offset: number) => Promise<ProtonReply<GameDirectoryUpdatePage>>
  enqueueGame: (gameId: string, channel: string, quality: string) => Promise<ProtonReply<GameDownloadJob>>
  enqueueLauncherInstaller: (gameId: string, jobId: string) => Promise<ProtonReply<LauncherInstallerDownloadJob>>
  previewRules: (gameId: string, jobId: string) => Promise<ProtonReply<GameRulesPreview>>
  applyRules: (gameId: string, jobId: string, revision: string) => Promise<ProtonReply<GameMaintenance>>
  restoreRules: (gameId: string, jobId: string) => Promise<ProtonReply<GameMaintenance>>
  verifyGame: (gameId: string, jobId: string) => Promise<ProtonReply<GameMaintenance>>
  uninstallGame: (gameId: string, jobId: string) => Promise<ProtonReply<GameMaintenance>>
  installerDetails: (jobId: string) => Promise<ProtonReply<InstallerDetails>>
  confirmInstaller: (jobId: string, runtimeKey: string) => Promise<ProtonReply<GameDownloadJob>>
  list(scope: 'active', cursor?: string): Promise<ProtonReply<DownloadPage>>
  list(scope: 'history', cursor?: string): Promise<ProtonReply<DownloadHistoryPage>>
  clearHistory: () => Promise<ProtonReply<null>>
}
export type ProtonReply<T> = { value: T } | IpcFailure | null

export type GameVerificationReceipt = GameMaintenance & { runId: string }

export async function replyValue<T>(reply: Promise<ProtonReply<T>>, unavailable: string) {
  // null 是拒绝该 IPC 调用的回执，和成功卸载时的 { value: null } 不同。
  const result = await reply
  if (result && 'value' in result) return result.value
  if (result) throw new Error(result.error || unavailable, { cause: result })
  throw new Error(unavailable)
}

export function errorText(error: unknown, unavailable: string) {
  return error instanceof Error ? error.message : unavailable
}

export type { VersionKind }

export function downloadKindLabel(kind: DownloadJob['kind'], t: (key: string) => string) {
  return versionLibraryForStorage(kind)?.label ?? t(`download.kind.${kind}`)
}

interface VersionLibrariesBridge {
  catalog: () => Promise<ProtonReply<VersionLibrary[]>>
  remote: (kind: VersionKind, force?: boolean) => Promise<ProtonReply<ProtonFamily[]>>
  local: (kind: VersionKind) => Promise<ProtonReply<ProtonLibrary>>
  remove: (kind: VersionKind, id: string) => Promise<ProtonReply<null>>
  importInstalled: (kind: VersionKind) => Promise<ProtonReply<ProtonImport | null>>
  forget: (kind: VersionKind, path: string) => Promise<ProtonReply<null>>
}

export function versionLibrary(desktop: Window['ssmt4Desktop'], kind: VersionKind) {
  const api = desktop?.versions
  if (api) return {
    remote: (force?: boolean) => api.remote(kind, force),
    local: () => api.local(kind),
    remove: (id: string) => api.remove(kind, id),
    importInstalled: () => api.importInstalled(kind),
    forget: (path: string) => api.forget(kind, path),
  }
}

// active 用于实际打开文件，next 和 overrides 描述下次启动以及各项的继承关系。
export interface StorageSnapshot extends IpcFailureDetails {
  active: Record<StorageKind | 'logs', string>
  next: Record<StorageKind | 'logs', string>
  overrides: Record<StorageKind, string | null>
  pending: boolean
  error: string | null
}

type ProbeState = 'available' | 'unavailable' | 'unknown'
export type SystemDependencies = Record<string, ProbeState | 'present'>
export interface AdapterInfo {
  name: string
  kind: 'integrated' | 'discrete' | 'virtual' | 'cpu' | 'other' | 'unknown'
  pci: string | null
  kernelDriver: string | null
  kernelVersion: string | null
  driver: string | null
  driverVersion: string | null
  provider: string | null
  api: string | null
}
export interface SystemInfo {
  cpu: string | null
  memory: number
  arch: string
  kernel: string
  selection: string[]
  packaging: string | null
  gl: { version: string, renderer: string, vendor: string | null, via: string } | null
  // 原生探测和显示会话工具独立失败，不以空设备列表代替无法读取的快照。
  native: {
    distribution: string | null, display: string | null, vulkan: string | null,
    vulkan32: ProbeState, vulkan64: ProbeState, gpus: AdapterInfo[],
  } | null
  probeErrors?: { native?: IpcFailure, gl?: IpcFailure }
}

// 系统设置由 Electron 主进程执行。浏览器预览没有桌面桥。
declare global {
  interface Window {
    readonly ssmt4Desktop?: {
      readonly recovery: boolean
      readonly databaseReady: boolean
      readonly startupIssue: boolean
      readonly runtimeUnavailable?: boolean
      onboarding?: () => Promise<OnboardingSnapshot | IpcFailure | null>
      completeOnboarding?: () => Promise<OnboardingSnapshot | IpcFailure | null>
      declineOnboarding?: () => void
      readonly metadata: MetadataBridge
      readonly resourceMissing: boolean
      readonly rendererSandboxed: boolean
      systemInfo: () => Promise<SystemInfo | null>
      systemDependencies: () => Promise<SystemDependencies | null>
      chooseGamePath: (kind: GamePathKind) => Promise<GamePathReply>
      gameProfiles: GameProfilesBridge
      modManagement: MigotoBridge
      remoteMods?: RemoteModBridge
      homeGames: (...args: [] | ['add' | 'select' | 'remove', string]) => Promise<HomeGames | IpcFailure | null>
      gameResources: {
        list: () => Promise<GameResource[] | IpcFailure | null>
        artwork: (id: string, role: 'icon' | 'background') => Promise<string | IpcFailure | null>
      }
      quit: () => void
      // 常用网址在系统浏览器中打开，回执表示系统已接受请求。
      openWebLink: (url: string) => Promise<boolean | IpcFailure>
      // 不传值读取实际登录项；null 表示调用被拒绝，并非登录项读取失败。
      autostart: (enabled?: boolean) => Promise<boolean | IpcFailure | null>
      storage: (...command: StorageCommand) => Promise<{ state: StorageSnapshot } | IpcFailure | null>
      resourceCheck: (action: ResourceAction, id?: string) => Promise<ResourceCheck | null>
      runtimeUpdates: (action: RuntimeUpdateAction) => Promise<RuntimeUpdate | IpcFailure | null>
      onResourceProgress: (callback: (progress: ResourceProgress) => void) => () => void
      versionCheck: (action: VersionAction, index?: number) => Promise<(IpcFailureDetails & { report?: ProgramVersions, opened?: boolean, error?: string }) | null>
      downloadConfig: {
        read: () => Promise<DownloadLimits | IpcFailure | null>
        save: (limits: DownloadLimits) => Promise<DownloadLimits | IpcFailure | null>
      }
      gameVerification?: {
        start: (gameId: string, jobId: string) => Promise<ProtonReply<GameVerificationReceipt>>
        status: (gameId: string, jobId: string, runId: string) => Promise<ProtonReply<GameVerificationReceipt>>
      }
      downloads: DownloadsBridge
      cache?: CacheBridge
      versions: VersionLibrariesBridge
    }
  }
}
