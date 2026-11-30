// 独立宿主的日志与 stdout 回执分开排空；只转发单行、有界的原生诊断。
import { localLogLine } from '../../src/shared/log-fields.ts'
const limit = 64 * 1024
const writerKinds = new Set(['writerDropped', 'writerRejected', 'writerUnavailable', 'writerTimeout'])
const missing = { module: 'process', event: 'host_stderr', level: 'WARNING', channel: 'stderr', message: '省略未分类的原生助手输出' }

function nativeEvent(bytes) {
  // 无法解析的行只输出固定摘要，不回显可能含有凭据的原文。
  try {
    const item = JSON.parse(bytes.toString('utf8'))
    if (item?.event && item.module && item.message) return item
  } catch { return undefined }
}

function collector(submit, warnings) {
  let parts = [], size = 0
  return {
    add(part) {
      // 空行和块末不保留空视图，连续分隔符也不能占满缓冲。
      if (!part.length) return
      size = Math.min(size + part.length, limit + 1)
      // 超限帧只计长度直到分隔符，不再持有溢出后的字节。
      if (size <= limit) parts.push(part)
    },
    async flush(complete) {
      if (!size) return
      const event = complete && size <= limit ? nativeEvent(Buffer.concat(parts, size)) : undefined
      if (!event) warnings.set('relayUnavailable', undefined)
      // 清空后才等待写者，下一帧不可能与超长或截断的前一帧拼接。
      parts = []; size = 0
      // 写者的拒绝影响最终状态，但不能阻塞助手或跳过后续帧。
      try { await submit(event ?? missing) }
      catch (error) {
        const kind = writerKinds.has(error?.captureKind) ? error.captureKind : 'writerUnavailable'
        warnings.set(kind, Math.min(Number.MAX_SAFE_INTEGER, (warnings.get(kind) ?? 0) + 1))
      }
    },
  }
}

async function consume(chunk, collector) {
  // 按字节拆帧，跨管道块的 UTF-8 字符在拼接完整后才解码。
  let offset = 0
  for (let end = chunk.indexOf(10); end >= 0; end = chunk.indexOf(10, offset)) {
    collector.add(chunk.subarray(offset, end))
    await collector.flush(true)
    offset = end + 1
  }
  collector.add(chunk.subarray(offset))
}

function summarize(warnings) {
  const result = Array.from(warnings, ([kind, count]) => count === undefined ? { kind } : { kind, count })
  // 只输出一次分类和计数，不打印原生帧、路径或传输异常。
  if (result.length) {
    const summary = result.map(({ kind, count }) => count === undefined ? kind : `${kind}=${count}`).join('、')
    console.warn(localLogLine('WARNING', 'electron.ipc', `原生助手日志转发不完整：${summary}`))
  }
  return result
}

export async function drainNativeLog(stream, submit) {
  const warnings = new Map()
  const reader = collector(submit, warnings)
  // 读完最后一帧与回执后，才结算助手的日志交付状态。
  try {
    for await (const chunk of stream) await consume(chunk, reader)
    await reader.flush(false)
  } catch {
    warnings.set('relayUnavailable', undefined)
  }
  return summarize(warnings)
}
