import type { WebContents } from 'electron'
import type { MetadataStatus } from '../desktop/metadata.ts'
import type { Preferences } from '../desktop/preferences.ts'
import type { LogEntry } from '../diagnostics/logging.ts'
import type { RuntimeSnapshot } from '../shared/toml.ts'
import type { windowPorts } from './ports.ts'

// 宿主在 Chromium 就绪前交付会话。会话号与日志会话号分别用于关闭校验和诊断。
export interface WindowSession {
  sessionId: string
  profile: string
  mode: MetadataStatus['mode']
  needsAttention: boolean
  databaseReady: boolean
  observeBrowser: boolean
  resourceMissing: boolean
  runtimeSnapshot?: boolean
  runtimeUnavailable?: boolean
  reportAttention: boolean
  reason?: string | null
  profileIssue?: string
}

// 主进程的致命故障和普通窗口事件使用相同的诊断字段。
type Level = 'INFO' | 'WARN' | 'WARNING' | 'ERROR' | 'FATAL'
export type Failure = Pick<LogEntry, 'event' | 'message' | 'code' | 'target'> & { level?: Level }
export type Report = (context: Failure, error: unknown) => void | Promise<void>
export type Operations = (module: string) => (level: Level, event: string, message: string) => Promise<void>
export type Subscribe = (contents: WebContents, page: URL) => () => void

// 仅列出窗口直接调用的写者能力，原生故障帧由通信层原样转交。
export interface DesktopLog {
  readonly sessionId?: string
  electron(entry: LogEntry & { level: Level }): Promise<unknown>
  native(frame: unknown): Promise<unknown>
  close(): Promise<void>
}

// 主窗口和只读救援窗口分别持有本轮会话的控制句柄。
export interface WindowControl {
  closed(sessionId: string): void
  restart(): void
  retry(token: string): void
}

// 窗口仅能注册和排空通信请求，不持有任务队列。
export interface Downloads {
  bind(contents: WebContents, page: URL): void
  shutdown(): Promise<boolean>
}

// 主文档的观测句柄在关窗时封存。无原档案访问权限的窗口没有此句柄。
interface MainConnection {
  runtimeDeclarations: { modules: RuntimeSnapshot, legacy: Record<string, unknown> }
  session: WindowSession
  logger: DesktopLog
  downloads: Downloads
  operations: Operations
  report: Report
  reportTransportFault(): void
  quit(): void
  quitting(): boolean
  restart(): void
}

// 入口注入宿主通信方法。窗口只接收授权后的结果，无需导入具体的 IPC 实现。
export interface DesktopBridge {
  hasDesktopSupervisor(): boolean
  execDesktop(root: string): void
  watchWindowShutdown(quit: () => void): WindowControl
  readRuntime(root: string): Promise<RuntimeSnapshot>
  openMetadataSession(): WindowSession
  openDesktopLog(root: string, signal: AbortSignal, reportFault: () => void): Promise<DesktopLog>
  bindLogViewer(contents: WebContents, connection: { page: URL, writer: DesktopLog }): () => void
  connectDownloads(session: WindowSession): Downloads
  accessPreferences(root: string, args: []): Promise<Preferences>
  prepareMinidump(root: string): Promise<string>
  gameMediaScheme: string
  connectMainWindow(view: ReturnType<typeof windowPorts>, connection: MainConnection): { close(): Promise<boolean> } | undefined
}
