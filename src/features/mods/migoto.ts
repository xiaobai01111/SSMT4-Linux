import type { IpcFailure } from '../../desktop/bridge'
import type { LocalModEntry } from './model'

// 尚未保存的导入器使用宿主填充的默认值；空路径表示尚未配置。
export interface MigotoOptions {
  executable: string
  packageDirectory: string
  libraryDirectory: string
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

// 旧版手动部署只能确认目录存在，两个版本字段为空。
export interface MigotoDeployment {
  library: string
  importer: string
}

export interface MigotoVersion {
  // size 为远端 ZIP 大小，不含解包后的文件与伴随签名清单。
  version: string
  size: number
  publishedAt: string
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
  }[]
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
  deploy(importer: string, packages: MigotoDeployment): Promise<MigotoSnapshot | IpcFailure>
  undeploy(importer: string): Promise<MigotoSnapshot | IpcFailure>
  mods(game: string, task: string, operation: ModOperation): Promise<LocalModEntry[] | IpcFailure | null>
  /** 原生端按当前安装代次与条目标识解析目录，由系统文件管理器打开。 */
  openModFolder(game: string, task: string, modId?: string): Promise<{ path: string } | IpcFailure>
}
