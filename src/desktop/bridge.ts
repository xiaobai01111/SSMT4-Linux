import type { CacheBridge } from '../features/storage/cache'
import type { GameDirectoryUpdatePage, GameInstallStatus, GameMaintenance } from '../features/games/install-status'
import type { GameCaptureWarning } from '../shared/diagnostics/game-capture-warning'
import type { MigotoBridge } from '../features/mods/migoto'
import type { RemoteModBridge, RemoteModProvider } from '../features/mods/model'

export type { GameDirectoryImport, GameDirectoryUpdate, GameDirectoryUpdatePage, GameInstallStatus, GameMaintenance, GameReleaseChoice } from '../features/games/install-status'

export type StorageKind = 'data' | 'config'
export type StorageCommand = ['read' | 'cancel' | 'restart'] | ['choose' | 'reset', StorageKind]
// 稳定代码用于选择本地化提示，error 仍保留宿主原文和诊断上下文。
interface IpcFailureDetails {
  operationId?: string
  errorCode?: string
  errorParams?: Record<string, string | number>
}
export type IpcFailure = IpcFailureDetails & { error: string }
export interface OnboardingSnapshot { status: 'started' | 'completed', version: string }

export type MetadataAction = 'restore' | 'accept'
// 选择只回传报告和项目标识，不传原始内容、目标路径或候选代次。
export interface MetadataSelection { reportId: string, items: { id: string, action: MetadataAction }[] }
export interface MetadataItem {
  id: string
  kind: string
  key: string
  state: string
  fields: string[]
  generation: number
  actions: MetadataAction[]
  reason?: string | null
  source?: 'trusted' | 'backup'
  needsConfiguration?: string[]
}
export interface MetadataStatus {
  reportId: string
  directory: string
  startedAt: number | null
  // 启停检查时间由宿主使用 Unix 秒；未完成或未能核对的历史状态独立表示。
  closedAt: number | null
  interrupted: boolean | null
  clean?: boolean | null
  mode: 'normal' | 'recovery'
  pending: boolean
  items: MetadataItem[]
  rebuild?: {
    items: { kind: string, key: string, status: 'trusted' | 'original' | 'unavailable' | 'archive', needsConfiguration: string[] }[]
    blocker: string | null
  }
  // 发布成功由宿主用 Unix 毫秒回执确认，保存待办不会生成回执。
  rebuiltAt?: number | null
}
export interface MetadataHistoryRow {
  kind: string
  key: string
  jobId?: string
  // 原生任务号和游标可能超过 JS 安全整数；历史只读，不能拿来重启任务。
  status: string
  hidden: boolean
  updatedMs?: number
  subjectKind?: string
  runId?: string
  cursor?: string
  action?: string
  revision?: string
  stageCount?: number
  retryOf?: string
  subjectId?: string
}
export interface MetadataHistoryPage { rows: MetadataHistoryRow[], nextCursor: string | null }
interface MetadataBridge {
  status: () => Promise<ProtonReply<MetadataStatus>>
  check: () => Promise<ProtonReply<MetadataStatus>>
  plan: (selection: MetadataSelection) => Promise<ProtonReply<MetadataStatus>>
  rebuild: (reportId: string) => Promise<ProtonReply<MetadataStatus>>
  cancel: () => Promise<ProtonReply<MetadataStatus>>
  history: (cursor?: string) => Promise<ProtonReply<MetadataHistoryPage>>
  restart: () => Promise<ProtonReply<MetadataStatus>>
}

export type GamePathKind = 'file' | 'directory'
// 只有用户确认选择才返回路径；系统故障和主动取消可在界面中分别提示。
export type GamePathReply = { status: 'selected', path: string } | { status: 'canceled' }
  | { status: 'unavailable', error?: string, operationId?: string }
export type GamePrefixAction = 'open-prefix' | 'backup-prefix' | 'rebuild-prefix'
type GameProfileReply<T> = { value: T } | IpcFailure
export type GameSession = { phase: 'idle' } | { phase: 'starting' | 'running' | 'stopping' | 'finishing', token: string }

// 预览解析草稿，启动与前缀操作仅使用存储快照，不接受临时启动命令。
interface GameProfilesBridge {
  read: (id: string) => Promise<GameProfileReply<unknown>>
  save: (id: string, json: string) => Promise<GameProfileReply<unknown>>
  preview: (id: string, json: string) => Promise<GameProfileReply<{ command: string }>>
  paths: (id: string, json: string) => Promise<GameProfileReply<{ executable: string, cwd: string }>>
  launch: (id: string) => Promise<{ value: { completed: true, captureWarnings?: GameCaptureWarning[] } } |
    (IpcFailure & { captureWarnings?: GameCaptureWarning[] })>
  session: (id: string) => Promise<GameProfileReply<GameSession>>
  stop: (id: string, token: string) => Promise<GameProfileReply<{ completed: true }>>
  prefix: (action: GamePrefixAction, id: string, path: string) => Promise<GameProfileReply<{ path: string }>>
}

export type ResourceAction = 'read' | 'edit' | 'check' | 'apply' | 'restore'
export type ResourceProgress = { total: number } | { current: string } | { finished: string, version: string | null }
export type VersionAction = 'read' | 'edit' | 'check' | 'open'
// 首页配置只保存资源 ID。图像、名称始终取自当前登记的游戏。
export interface HomeGames { ids: string[], selected: string | null }
export interface GameResource { id: string, name: string, revision: string, iconPath: string, backgroundPath: string, hasBackground: boolean }
export interface ProgramVersions {
  local: string
  configuration: string
  worktree?: true
  sources: { name: string, release?: { tag?: string, status?: 'update' | 'current' | 'local_newer' | 'unknown' | 'unavailable', error?: string } }[]
}
export interface ResourceCheck extends IpcFailureDetails {
  sources: { id: string, name: string }[]
  configuration: string
  missing?: boolean
  directory?: string
  selected?: string
  // 跨 IPC 保留旧整数和点分版本的文本，避免大整数丢失精度。
  local?: Record<string, string>
  preview: { commit: string, remote: Record<string, string>, available: boolean, games?: Record<string, boolean> } | null
  localGames?: Record<string, string>
  changed?: boolean
  error?: string
}

export interface ProtonRelease { id: string, version: string, source: string, familyId?: string, published: string, prerelease?: boolean, arch: string, size: number }
export interface ProtonFamily { id: string, name: string, versions: ProtonRelease[], installable: boolean, error: string | null, fetchedAt?: number | null }
export interface LocalProton {
  id: string, version: string, path: string, source: string, family: string
  // 来源与附件架构来自登记；外部安装及无证据的旧收据不推测这些值。
  familyId: string | null, arch: string | null, packageType: 'binary' | 'source' | 'unknown'
  managed: boolean, imported?: boolean, missing?: boolean
}
export interface ProtonImport { path: string, added: boolean }
export interface ProtonLibrary { directory: string, versions: LocalProton[], warnings: string[] }
// 全局字节速率是 u64；跨 IPC 保留十进制文本，不把已保存的大整数转成浮点数。
export interface DownloadLimits { activeTasks: number, connections: number, perFile: number, globalBytesPerSecond: string, networkTimeoutSeconds: number }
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
export type GameDownloadJob = JobProgress & { kind: 'game', gameId: string }
export type LauncherInstallerDownloadJob = JobProgress & { kind: 'launcherInstaller', releaseId: string, destinationPath: string }
export type DownloadJob = GameDownloadJob | LauncherInstallerDownloadJob | (JobProgress & { kind: VersionKind | 'migoto' | 'remoteMod', releaseId: string })

export interface GameRulesPreview {
  phase: 'ready' | 'applied' | 'applying' | 'restoring', revision: string
  bytes: string, blocked: boolean, paths: string[], launcher: string | null, steamDeck?: boolean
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
  enqueueMigoto: (source: string, version: string) => Promise<ProtonReply<DownloadJob>>
  enqueueRemoteMod: (game: string, task: string, provider: RemoteModProvider, item: number, file: number, name: string, grant?: string) => Promise<ProtonReply<DownloadJob>>
  gameStatus: (gameId: string) => Promise<ProtonReply<GameInstallStatus>>
  // 空入口由宿主按明确的渠道解析；手填入口必须相对于选定根目录。
  bindGameDirectory: (gameId: string, root: string, channel: string, entry: string) => Promise<ProtonReply<{ ok: true }>>
  forgetGameDirectory: (gameId: string, jobId: string) => Promise<ProtonReply<{ ok: true }>>
  // 更新操作只引用导入代次、选择的画质和宿主冻结的计划；页面不能指定正文文件或来源。
  checkGameDirectoryUpdate: (gameId: string, jobId: string, quality: string) => Promise<ProtonReply<{ ok: true }>>
  applyGameDirectoryUpdate: (gameId: string, jobId: string, token: string) => Promise<ProtonReply<{ ok: true }>>
  gameDirectoryUpdateFiles: (gameId: string, jobId: string, token: string, offset: number) => Promise<ProtonReply<GameDirectoryUpdatePage>>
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

export type VersionKind = 'proton' | 'dxvk' | 'vkd3d'

// 保留 Proton 的品牌大小写，两个图形库使用大写缩写。
export function versionKindLabel(kind: VersionKind) {
  return kind === 'proton' ? 'Proton' : kind.toUpperCase()
}

export function downloadKindLabel(kind: DownloadJob['kind'], t: (key: string) => string) {
  return kind === 'proton' || kind === 'dxvk' || kind === 'vkd3d' ? versionKindLabel(kind) : t(`download.kind.${kind}`)
}

// 各资源的 IPC 回执使用同一结构，导入操作只属于 Proton。
interface VersionsBridge {
  remote: (force?: boolean) => Promise<ProtonReply<ProtonFamily[]>>
  local: () => Promise<ProtonReply<ProtonLibrary>>
  remove: (id: string) => Promise<ProtonReply<null>>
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
      onboarding?: () => Promise<OnboardingSnapshot | IpcFailure | null>
      completeOnboarding?: () => Promise<OnboardingSnapshot | IpcFailure | null>
      readonly metadata: MetadataBridge
      readonly resourceMissing: boolean
      readonly rendererSandboxed: boolean
      systemInfo: () => Promise<SystemInfo | null>
      systemDependencies: () => Promise<SystemDependencies | null>
      chooseGamePath: (kind: GamePathKind) => Promise<GamePathReply>
      gameProfiles: GameProfilesBridge
      migoto: MigotoBridge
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
      onResourceProgress: (callback: (progress: ResourceProgress) => void) => () => void
      versionCheck: (action: VersionAction, index?: number) => Promise<(IpcFailureDetails & { report?: ProgramVersions, opened?: boolean, error?: string }) | null>
      downloadConfig: {
        read: () => Promise<DownloadLimits | IpcFailure | null>
        save: (limits: DownloadLimits) => Promise<DownloadLimits | IpcFailure | null>
      }
      downloads: DownloadsBridge
      cache?: CacheBridge
      dxvk: VersionsBridge
      vkd3d: VersionsBridge
      proton: VersionsBridge & {
        importInstalled: () => Promise<ProtonReply<ProtonImport | null>>
        forget: (path: string) => Promise<ProtonReply<null>>
      }
    }
  }
}
