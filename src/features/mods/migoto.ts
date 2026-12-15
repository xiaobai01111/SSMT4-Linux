import type { IpcFailure } from '../../desktop/bridge'
import type { MigotoMode } from '../games/launch'
import type { LocalModEntry } from './model'

// 角色表示检查或选择方式。来源是宿主核对过的资源条目 ID，手动依赖可以没有来源。
export interface MigotoDependency {
  role: string
  source?: string
  version?: string
  size?: number
  sha256?: string
}

export type ModWorkspace = string

export interface MigotoCapability {
  mode: MigotoMode
  workspace: ModWorkspace
  dependencies: MigotoDependency[]
}

// 历史任务缺少当前映射，只允许按原游戏、任务和模式撤销。
export interface RetiredDeployment {
  gameId: string
  taskId: string
  mode: MigotoMode
}

// 资源声明字段及类型，存档仍以加载器标识隔离，未设置的可选项沿用上游模板。
export type ToolValue = string | boolean | number
export type ToolOptions = Record<string, ToolValue>
export type ToolSettings = Partial<Record<MigotoMode, ToolOptions>>

// 尚未保存的导入器使用宿主填充的默认值；空路径表示尚未配置。
export interface MigotoOptions {
  executable: string
  packageDirectory: string
  libraryDirectory: string
  dx12Library?: string
  tools?: Record<string, ToolSettings>
  arguments: string
  method: 'direct' | 'shell'
  priority: 'idle' | 'belowNormal' | 'normal' | 'aboveNormal' | 'high'
  // 启动延迟以毫秒传输，等待超时以秒传输。
  delay: number
  timeout: number
  injection: 'hook' | 'direct'
  forceRendering: boolean
  silentWarnings: boolean
  hunting: boolean
  exportShaders: boolean
  callLogging: boolean
  debugLogging: boolean
}

// 空版本使用已配置的本地资源，或者由所选模式决定固定版本。
export interface MigotoDeployment {
  library: string
  importer: string
}

export interface MigotoVersion {
  // size 为远端 ZIP 大小，不含解包后的文件与伴随签名清单。
  version: string
  size: number
  publishedAt: string
  // 固定组件的目录记录和发行清单都返回 ZIP 摘要；旧资源包不要求此字段。
  sha256?: string
  // 缺少可验证的附件时仍显示发行版本，但不能发起下载。
  downloadable?: boolean
}

export interface MigotoSnapshot {
  enabled: boolean
  dataDir: string
  retiredDeployments?: RetiredDeployment[]
  // 安装任务编号可能超过 JS 安全整数；没有安装记录时省略 taskId。
  importers: {
    id: string
    name: string
    repo: string
    gameId: string
    gameName?: string
    options: MigotoOptions
    taskId?: string
    deployment?: MigotoDeployment
    deploymentMode?: MigotoMode
    dx12Deployments?: MigotoMode[]
    staleDeployments?: MigotoMode[]
    capabilities?: MigotoCapability[]
    // 资源策略独立于直启参数，旧版宿主的快照可能未提供。
    optimizeDx11Ini?: boolean
    // 仅用于游戏本体直启，旧版清单可省略。
    dx11?: { argument: string }
    // 登记的上游发行物；本地文件是否匹配须另行检测。
    dx12?: {
      importer: string, argument: string, version: string, sha256: string
      package?: string
      adapter?: { id: string, version: string, sha256: string }
    }
    wwmiDx12?: {
      package: string, version: string, size: number, sha256: string, runtimeSha256: string
      reshade?: { version: string, size: number, sha256: string, runtimeSha256: string }
    }
    overtone?: {
      version: string, game: string, library: string, argument: string, releaseUrl: string
      dxgiSha256: string, d3d12Sha256: string, startSha256: string
      compiler?: { version: string, sha256: string }
    }
    // 兼容旧清单。信息项不表示支持启动，也不提供下载或测试操作。
    dx12Status?: { importer: string, version: string }
    vulkan?: { importer: string, version: string }
  }[]
}

export interface MigotoCheckResult {
  checks: {
    id: string, status: 'verified' | 'present' | 'missing' | 'unknown', detail?: string
    entryConflict?: { registered: string, custom: string }
  }[]
  ready: boolean
}

// 条目仅表示已选目录下的可见文件或文件夹，不是后端已加载 Mod 的凭据。
export interface ModAssetInspection {
  path: string
  exists: boolean
  entries: string[]
}

// 每次保存只改动一个作用域：全局开关或指定导入器的整套设置。
export type MigotoChange = { enabled: boolean } | { importer: string, settings: MigotoOptions }

export type ModAction = 'enable' | 'disable' | 'uninstall'
export type ModOperation = { kind: 'list' }
  | { kind: 'change', ids: string[], action: ModAction }
  | { kind: 'import' }
  | { kind: 'import-archive' }

// 只有原生库的当前搭配决定启停。WWMI 的双目录标识不进入此协议。
export interface OvertoneMod {
  id: string
  name: string
  object: string
  relativePath: string
  enabled: boolean
  hasCover: boolean
}

export interface OvertoneLibrary {
  entries: OvertoneMod[]
  presets: string[]
  current: string | null
  revision: string
}

export type OvertoneChange =
  | { kind: 'import' | 'import-archive' }
  | { kind: 'toggle', id: string, enabled: boolean }
  | { kind: 'remove', id: string }
  | { kind: 'save' | 'apply' | 'delete', name: string }

export interface MigotoBridge {
  read(): Promise<MigotoSnapshot | IpcFailure>
  save(change: MigotoChange): Promise<MigotoSnapshot | IpcFailure>
  local(source: string): Promise<MigotoVersion[] | IpcFailure>
  releases(source: string): Promise<MigotoVersion[] | IpcFailure>
  deploy(importer: string, taskId: string, mode: MigotoMode, packages: MigotoDeployment): Promise<MigotoSnapshot | IpcFailure>
  undeploy(importer: string, taskId: string, mode: MigotoMode): Promise<MigotoSnapshot | IpcFailure>
  undeployRetired(gameId: string, taskId: string, mode: MigotoMode): Promise<MigotoSnapshot | IpcFailure>
  mods(game: string, task: string, operation: { kind: 'cover', id: string }, workspace: ModWorkspace): Promise<{ image: string } | IpcFailure>
  mods(game: string, task: string, operation: ModOperation | (OvertoneChange & { revision?: string }), workspace: ModWorkspace): Promise<LocalModEntry[] | OvertoneLibrary | IpcFailure | null>
  /** 原生端按当前安装代次与条目标识解析目录，由系统文件管理器打开。 */
  openModFolder(game: string, task: string, modId: string | undefined, workspace: ModWorkspace): Promise<{ path: string } | IpcFailure>
  inspectModAssets(game: string, task: string, workspace: ModWorkspace): Promise<ModAssetInspection | IpcFailure>
  openModAssets(game: string, task: string, workspace: ModWorkspace | MigotoMode): Promise<{ path: string } | IpcFailure>
}
