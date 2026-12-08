import type { IpcFailure } from '../../desktop/bridge'
import type { MigotoMode } from '../games/launch'
import type { LocalModEntry } from './model'

export const reshadeAddonSource = 'reshade-addon'

// 尚未保存的导入器使用宿主填充的默认值；空路径表示尚未配置。
export interface MigotoOptions {
  executable: string
  packageDirectory: string
  libraryDirectory: string
  dx12Library?: string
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
    dx12Deployments?: Exclude<MigotoMode, 'dx11'>[]
    // 登记的上游发行物；本地文件是否匹配须另行检测。
    dx12?: {
      importer: string, argument: string, version: string, sha256: string
      package?: 'projectbunny'
      adapter?: { id: 'zzmidx12', version: string, sha256: string }
    }
    wwmiDx12?: {
      package: 'wwmi-dx12', version: string, size: number, sha256: string, runtimeSha256: string
      reshade?: { version: string, size: number, sha256: string, runtimeSha256: string }
    }
    // 信息项不表示支持启动，也不提供下载或测试操作。
    dx12Status?: { importer: 'wwmi-dx12-rt', version: string }
    vulkan?: { importer: 'efmi-vulkan', version: string }
  }[]
}

export interface MigotoCheckResult {
  checks: { id: string, status: 'verified' | 'present' | 'missing' | 'unknown', detail?: string }[]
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
  | { kind: 'import', enabled: boolean }
  | { kind: 'import-archive' }

export interface MigotoBridge {
  read(): Promise<MigotoSnapshot | IpcFailure>
  save(change: MigotoChange): Promise<MigotoSnapshot | IpcFailure>
  local(source: string): Promise<MigotoVersion[] | IpcFailure>
  releases(source: string): Promise<MigotoVersion[] | IpcFailure>
  deploy(importer: string, taskId: string, mode: MigotoMode, packages: MigotoDeployment): Promise<MigotoSnapshot | IpcFailure>
  undeploy(importer: string, taskId: string, mode: MigotoMode): Promise<MigotoSnapshot | IpcFailure>
  mods(game: string, task: string, operation: ModOperation): Promise<LocalModEntry[] | IpcFailure | null>
  /** 原生端按当前安装代次与条目标识解析目录，由系统文件管理器打开。 */
  openModFolder(game: string, task: string, modId?: string): Promise<{ path: string } | IpcFailure>
  inspectModAssets(game: string, task: string): Promise<ModAssetInspection | IpcFailure>
  openModAssets(game: string, task: string): Promise<{ path: string } | IpcFailure>
}
