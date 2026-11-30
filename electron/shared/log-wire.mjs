import { isRendererLevel } from './ipc.mjs'

// 限制编码后的帧字节数，而非 JavaScript 字符数。
export const frameBytes = 64 * 1024
const uuid = /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i
export const failureCodes = new Set(['INVALID','NOT_FOUND','DENIED','BUSY','NO_SPACE','UNAVAILABLE'])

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

// 握手校验固定协议与等级拼写，不从页面接受模式切换。
export function handshake(line) {
  const { sessionId, v, levels } = JSON.parse(line)
  if (v !== 2 || !uuid.test(sessionId) || !Array.isArray(levels) || !levels.includes('ERROR') || !levels.every(isRendererLevel)) {
    throw new Error('原生日志握手失败')
  }
  return { sessionId }
}

export function unwrap(response) {
  if (response?.ok === true && Object.hasOwn(response, 'value')) return response.value
  // 不把本机路径或未知助手的回显透传给页面。
  const code = failureCodes.has(response?.code) ? response.code : 'UNAVAILABLE'
  throw Object.assign(new Error('诊断操作未完成'), { code })
}
