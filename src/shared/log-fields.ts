// 每项按 JSON 转义后的 UTF-8 字节计费，总额为宿主帧头和换行留出空间。
export const textLimits = {
  module: 256, event: 256, message: 8192, code: 256, cause: 8192,
  stack: 16384, file: 2048, taskId: 256, operationId: 128, gameId: 96, phase: 96,
  target: 128, channel: 64, requestId: 128, traceId: 64, spanId: 64, parentSpanId: 64,
} as const

const encoder = new TextEncoder()
const clipped = '…[已截断]'

function bounded(value: string, limit: number) {
  // 长字段只取有限前缀计量，避免在故障处理期间编码整份大堆栈。
  const prefix = value.slice(0, limit)
  if (prefix === value && encoder.encode(JSON.stringify(prefix)).length - 2 <= limit) return value
  // 超限字段不发送不完整的正文，其余合规字段仍可交付。
  return clipped
}

export function boundLogFields<T extends object>(entry: T): T {
  const result = { ...entry }
  // 不接受任意对象的字符串转换，只有既有文本字段需要处理。
  for (const [name, limit] of Object.entries(textLimits)) {
    const key = name as keyof T
    const value = entry[key]
    if (typeof value === 'string') Object.assign(result, { [key]: bounded(value, limit) })
  }
  return result
}

// 诊断只需要地址的来源与路径，查询、片段、用户信息和内嵌资源正文不参与定位。
export function publicLogSource(source?: string | null) {
  const value = source?.trim()
  if (!value || /^data:/i.test(value)) return undefined
  const end = value.search(/[?#]/)
  const path = end < 0 ? value : value.slice(0, end)
  return path.replace(/^((?:[a-z][a-z\d+.-]*:)?\/\/)[^/]*@/i, '$1') || undefined
}

// 仅供宿主不可达时输出已知安全的固定提示，不打印原始异常。
export function localLogLine(level: 'WARNING' | 'ERROR', target: string, message: string) {
  const timestamp = new Date().toISOString().replace('T', ' ').slice(0, 23)
  return `${timestamp} ${level} [${target}] ${message}`
}
