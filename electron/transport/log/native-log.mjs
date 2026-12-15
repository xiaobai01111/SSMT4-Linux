// 独立宿主的日志与 stdout 回执分开排空；只转发单行、有界的原生诊断。
import { boundLogFields, localLogLine } from '../../../src/shared/logFields.ts'
import { batchLimit, controlEnvelope, externalBatch, frameBytes, severeLogLevel } from './log-wire.mjs'

// 预算按写者原样编码计量。逗号与末尾换行合计为每条一个额外字节。
const batchBytes = frameBytes - Buffer.byteLength(JSON.stringify(controlEnvelope(externalBatch, { events: [] })))
// 每条游戏管道独立限量；共享写者也有自己的全局排队上限。
const waitingLimit = 512
const waitingBudget = 8 * frameBytes
const writerKinds = new Set(['writerDropped', 'writerRejected', 'writerUnavailable', 'writerTimeout'])
const missing = { module: 'process', event: 'host_stderr', level: 'WARNING', channel: 'stderr', message: '省略未分类的原生助手输出' }

function nativeEvent(bytes) {
  // 无法解析的行只输出固定摘要，不回显可能含有凭据的原文。
  try {
    const item = JSON.parse(bytes.toString('utf8'))
    if (item?.event && item.module && item.message) return item
  } catch { return undefined }
}

function collector(warnings) {
  let parts = [], size = 0
  return {
    add(part) {
      // 空行和块末不保留空视图，连续分隔符也不能占满缓冲。
      if (!part.length) return
      size = Math.min(size + part.length, frameBytes)
      // 帧限额包含换行；达到限额后不再引用前缀或溢出的块。
      if (size < frameBytes) parts.push(part)
      else parts = []
    },
    pop(complete) {
      if (!size) return
      const event = complete && size < frameBytes
        ? nativeEvent(parts.length === 1 ? parts[0] : Buffer.concat(parts, size)) : undefined
      if (!event) warnings.set('relayUnavailable', undefined)
      // 失败帧不能与下一帧拼接，也不回显原生输出。
      parts = []; size = 0
      return event ?? missing
    },
  }
}

function* consume(chunk, reader) {
  // 按字节拆帧，跨管道块的 UTF-8 字符在拼接完整后才解码。
  let offset = 0
  for (let end = chunk.indexOf(10); end >= 0; end = chunk.indexOf(10, offset)) {
    reader.add(chunk.subarray(offset, end))
    const event = reader.pop(true)
    if (event) yield event
    offset = end + 1
  }
  reader.add(chunk.subarray(offset))
}

async function* nativeEvents(stream, warnings) {
  const reader = collector(warnings)
  try {
    for await (const chunk of stream) yield* consume(chunk, reader)
    const last = reader.pop(false)
    if (last) yield last
  } catch {
    warnings.set('relayUnavailable', undefined)
  }
}

function count(warnings, kind, total) {
  if (!total) return
  const previous = warnings.get(kind) ?? 0
  warnings.set(kind, Math.min(Number.MAX_SAFE_INTEGER, previous + total))
}

function submitFailure(warnings, error, total) {
  // 写入前已断开或对端明确未接纳，有别于发送后失去回执。
  if (error?.captureKind === 'writerUnavailable' && ['notSent', 'confirmed'].includes(error.delivery)) {
    return count(warnings, 'writerNotAccepted', total)
  }
  count(warnings, writerKinds.has(error?.captureKind) ? error.captureKind : 'writerUnavailable', total)
}

function gameQueue(submit, warnings) {
  const waiting = []
  let waitingBytes = 0, pumping

  function fits(bytes, reserved = 0) {
    return waiting.length < waitingLimit - (reserved ? batchLimit : 0) && waitingBytes + bytes <= waitingBudget - reserved
  }

  function roomFor(bytes, urgent) {
    if (!urgent) return fits(bytes, frameBytes)
    // 只淘汰较低等级，留下来的记录仍保持原先顺序。
    while (!fits(bytes)) {
      const index = waiting.findIndex(item => !item.urgent)
      if (index < 0) return false
      waitingBytes -= waiting.splice(index, 1)[0].bytes
      count(warnings, 'writerDropped', 1)
    }
    return true
  }

  function take() {
    const events = []
    let bytes = 0
    for (const item of waiting) {
      if (events.length === batchLimit || bytes + item.bytes > batchBytes) break
      events.push(item.event)
      bytes += item.bytes
    }
    waiting.splice(0, events.length)
    waitingBytes -= bytes
    return events
  }

  async function pump() {
    while (waiting.length) {
      const events = take()
      try {
        const { dropped, rejected } = await submit(events)
        // 丢弃与拒收使用回执实测条数，已处理的记录不计入告警。
        count(warnings, 'writerDropped', dropped)
        count(warnings, 'writerRejected', rejected)
      } catch (error) {
        // 整批回执中断时只结算这批，不重放可能已经接纳的记录。
        submitFailure(warnings, error, events.length)
      }
    }
    pumping = undefined
  }

  return {
    add(value) {
      // 沿用单条通道的字段限制，再按实际封套编码大小检查能否发送。
      const event = boundLogFields(value)
      let bytes
      try { bytes = Buffer.byteLength(JSON.stringify(event)) + 1 }
      catch { bytes = Infinity }
      if (bytes > batchBytes) return count(warnings, 'writerRejected', 1)
      const urgent = severeLogLevel(event.level)
      if (!roomFor(bytes, urgent)) return count(warnings, 'writerDropped', 1)
      waiting.push({ event, bytes, urgent })
      waitingBytes += bytes
      // 同一轮读取凑批；即使没有后续帧，下一轮也提交并且最多等待一个回执。
      pumping ??= new Promise(resolve => setImmediate(resolve)).then(pump)
    },
    settle: () => pumping,
  }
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
  for await (const event of nativeEvents(stream, warnings)) {
    try { await submit(event) }
    catch (error) { submitFailure(warnings, error, 1) }
  }
  return summarize(warnings)
}

export async function drainGameLog(stream, submit) {
  const warnings = new Map()
  const queue = gameQueue(submit, warnings)
  // 独立读取管道，不用逐条等待写者，也不把游戏生命周期绑到设备 I/O。
  for await (const event of nativeEvents(stream, warnings)) queue.add(event)
  await queue.settle()
  return summarize(warnings)
}
