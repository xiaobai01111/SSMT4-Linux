import { volumeReasons } from '../../../src/shared/metadataStatus.ts'

// 握手与窗口日志共用同一套协议等级。
const levels = new Set(['INFO', 'ERROR', 'DEBUG', 'WARN', 'FATAL', 'TRACE', 'WARNING', 'CRITICAL'])
export const isRendererLevel = value => levels.has(value)

// 限制编码后的帧字节数，而非 JavaScript 字符数。
export const frameBytes = 64 * 1024
export const batchLimit = 64
export const externalBatch = 'externalBatch'
export const controlEnvelope = (action, args) => ({ v: 2, action, args })
export const severeLogLevel = level => level === 'ERROR' || level === 'FATAL' || level === 'CRITICAL'
const uuid = /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i
export const failureCodes = new Set([
  'INVALID', 'NOT_FOUND', 'DENIED', 'BUSY', 'NO_SPACE', 'UNAVAILABLE',
  'CONFIG_PUBLISHED_UNSYNCED', 'CONFIG_READ_ONLY', ...Object.keys(volumeReasons),
])

export async function readReply(chunks, limit = 512) {
  const parts = []
  let size = 0
  for (;;) {
    const { done, value } = await chunks.next()
    if (done) throw new Error('原生日志管道已关闭')
    size += value.length
    // 半条回执有上限；收到两条也不能留一条冒充下个请求的答复。
    if (size > limit) break
    parts.push(value)
    const newline = value.indexOf(10)
    if (newline < 0) continue
    if (newline !== value.length - 1) break
    return Buffer.concat(parts, size).toString('utf8', 0, size - 1)
  }
  throw new Error('原生日志回执过长或格式无效')
}

// 解析失败时不能把原始协议回执连同 V8 的语法诊断交给调用方。
export function parseReply(line) {
  try { return JSON.parse(line) } catch { throw new Error('原生日志回执无效') }
}

// 握手校验固定协议与等级拼写，不从页面接受模式切换。
export function handshake(line) {
  const { sessionId, v, levels } = parseReply(line)
  if (v !== 2 || !uuid.test(sessionId) || !Array.isArray(levels) || !levels.includes('ERROR') || !levels.every(isRendererLevel)) {
    throw new Error('原生日志握手失败')
  }
  return { sessionId }
}

export function unwrap(response) {
  if (response?.ok === true && Object.hasOwn(response, 'value')) return response.value
  // 不把本机路径或未知助手的回显透传给页面。
  const code = failureCodes.has(response?.code) ? response.code : 'UNAVAILABLE'
  throw Object.assign(new Error(code), { code })
}

export function externalReceipt(line, count) {
  const reply = parseReply(line)
  // 只有原生明确拒绝整个请求才能把条数归为未接纳；其它畸形回执不证明未生效。
  if (reply?.ok === false && reply.code === 'INVALID') return 'invalid event'
  if (reply?.ok === false && reply.code === 'BUSY') return 'busy'
  if (reply?.ok === true && reply.value) {
    const { accepted, dropped, rejected } = reply.value
    if ([accepted, dropped, rejected].every(value => Number.isSafeInteger(value) && value >= 0)
      && accepted + dropped + rejected === count) return { accepted, dropped, rejected }
  }
  throw new Error('批量日志回执无效')
}
