import { boundLogFields, localLogLine } from '../shared/log-fields.ts'
import { knownDiagnostic } from '../shared/diagnostics/events.ts'

type DiagnosticLevel = 'WARNING' | 'ERROR'
type LogLevel = 'INFO' | DiagnosticLevel

// 业务位置使用 module 和 event 标识，可选的文件与行号只在调用方已知时提供。
export interface LogEntry {
  module: string
  event: string
  message: string
  code?: string
  // 原因链和堆栈分开传递，以免调用方把相同正文重复嵌入消息。
  cause?: string
  stack?: string
  file?: string
  line?: number
  // 关联标识由业务调用方提供，不能替代宿主生成的会话标识。
  taskId?: string
  operationId?: string
  gameId?: string
  phase?: string
  durationMs?: number
  target?: string
  channel?: string
  requestId?: string
  traceId?: string
  spanId?: string
  parentSpanId?: string
  fields?: Record<string, unknown>
  tags?: string[]
}

type LogEvent = LogEntry & { level: LogLevel }
// 后备出口只接收已经序列化的单行诊断。
type PrintDiagnostic = (line: string, level: DiagnosticLevel) => void
const consoleMethod = { ERROR: 'error', WARNING: 'warn' } as const

interface LogBridge {
  readonly sessionId?: string
  // 写入已确认才算交付；拒绝只用于触发不含原文的后备提示。
  readonly write: (event: LogEvent) => Promise<void>
  readonly writeBatch?: (events: LogEvent[]) => Promise<{ accepted: number, dropped: number }>
}

declare global {
  interface Window {
    readonly ssmt4Logging?: LogBridge
  }
}

// 自动采集事件的诊断文本为静态值，通道故障时也可安全显示。
export const rendererErrors = {
  vue: {
    module: 'nuxt', event: 'vue_error', code: 'VUE_COMPONENT_ERROR', message: 'Vue 组件执行失败',
  },
  rejection: {
    module: 'nuxt', event: 'unhandled_rejection', code: 'UNHANDLED_REJECTION', message: 'Promise 拒绝未被处理',
  },
  resource: {
    module: 'nuxt', event: 'resource_load_failed', code: 'RESOURCE_LOAD_FAILED', message: '页面资源加载失败',
  },
  app: {
    module: 'nuxt', event: 'app_error', code: 'NUXT_APP_ERROR', message: 'Nuxt 应用执行失败',
  },
  runtime: {
    module: 'nuxt', event: 'window_error', code: 'WINDOW_ERROR', message: '页面脚本错误未被捕获',
  },
} as const

// 宿主不可用时只报告交付失败，不把可能已经写入的原文再打印一遍。
const browserMessage = '前端诊断未能交给桌面宿主'

const optionalContext = ['operationId','gameId','phase','target','channel','requestId','traceId','spanId','parentSpanId','fields','tags'] as const

// 只有宿主能填写会话、来源和时间。显式选取跨进程字段，屏蔽调用方对象的额外属性。
function eventFor(level: LogLevel, entry: LogEntry): LogEvent {
  const { module, event, message, code, cause, stack, file, line, taskId, durationMs } = entry
  const context = Object.fromEntries(optionalContext.filter(key => entry[key] !== undefined).map(key => [key, entry[key]]))
  return boundLogFields({ ...context, level, module, event, message, code, cause, stack, file, line, taskId, durationMs })
}

function fallbackLine(event: LogEntry, level: DiagnosticLevel, operationId?: string) {
  const known = knownDiagnostic(event.module, event.event) ??
    Object.values(rendererErrors).find(item => item.module === event.module && item.event === event.event)
  const suffix = operationId ? ` [诊断 ${operationId}]` : ''
  return localLogLine(level, 'frontend', (known?.message ?? browserMessage) + suffix)
}

async function deliver(event: LogEvent, bridge: LogBridge | undefined, onFailure: (event: LogEvent) => void) {
  if (!bridge) return onFailure(event)
  try {
    // 窗口关闭时 IPC 可能拒绝，错误监听器仍需正常返回，防止再次触发 rejection。
    await bridge.write(event)
  } catch {
    onFailure(event)
  }
}

export function createLogger(bridge?: LogBridge, print: PrintDiagnostic = (line, level) => console[consoleMethod[level]](line), operationId?: string) {
  const onFailure = (event: LogEvent) => {
    // 普通成功和导航不需要控制台后备，也不能伪装成异常。
    const { level } = event
    if (level !== 'INFO') print(fallbackLine(event, level, operationId), level)
  }
  const at = (level: LogLevel) => (entry: LogEntry) => deliver(eventFor(level, entry), bridge, onFailure)
  return {
    info: at('INFO'),
    warning: at('WARNING'),
    error: at('ERROR'),
  }
}

function describeThrown(value: unknown) {
  // 拒绝原因可以是任意 JavaScript 值，不执行用户对象上的序列化逻辑。
  if (typeof value === 'object' && value !== null) return '抛出的值为非 Error 对象'
  if (typeof value === 'function') return '抛出的值为函数'
  return String(value)
}

function causeChain(reason: unknown) {
  const messages: string[] = []
  let current = reason
  // 第三方可能构造循环的 cause，限制遍历深度。普通对象无需读取或序列化其属性。
  while (messages.length < 8 && current instanceof Error) {
    messages.push(current.message || current.name)
    current = current.cause
  }
  if (current !== undefined && messages.length < 8) messages.push(describeThrown(current))
  return messages.join('\n') || '未提供错误原因'
}

export function errorDetails(reason: unknown): Pick<LogEntry, 'cause' | 'stack'> {
  try {
    const stack = reason instanceof Error ? reason.stack : undefined
    return { cause: causeChain(reason), stack: typeof stack === 'string' ? stack : undefined }
  } catch {
    // 自定义错误属性可能抛出异常，仍须交付原始事件的分类。
    return { cause: '无法读取前端错误详情' }
  }
}
