import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createInterface } from 'node:readline'
import { helperPath } from './helper.mjs'
import { helperEnv, helperFailure, parseNativeReply } from './native.mjs'
import { drainGameLog } from './log/native-log.mjs'
import { externalBatch } from './log/log-wire.mjs'

// 仅流式操作需要直接管理子进程。诊断管道独立于 stdout，只保留末尾的有界文本。
export function openStream(root, args, { id = randomUUID(), input, env, detached = false, log = false }) {
  const stdio = log ? ['pipe', 'pipe', 'pipe', 'pipe'] : 'pipe'
  const child = spawn(helperPath(root), args, { cwd: root, detached, stdio, env: helperEnv(id, env) })
  const done = waitForExit(child, id)
  child.stdin.end(input)
  return { child, done }
}

function waitForExit(child, id) {
  let stderr = '', pipeFailure, startFailure
  child.stderr.setEncoding('utf8').on('data', text => { stderr = (stderr + text).slice(-65536) })
  child.stderr.on('error', error => { pipeFailure = error })
  // 对端可能在提前退出时拒收输入，最终以退出状态和对应诊断为准。
  child.stdin.on('error', error => { if (error.code !== 'EPIPE') pipeFailure = error })
  return new Promise(resolve => {
    // 启动失败仍会触发 close。等待所有管道关闭后交付诊断，不向窗口暴露助手路径。
    child.once('error', error => { startFailure = error.code })
    child.once('close', (code, signal) => {
      const status = startFailure ?? signal ?? code
      resolve(status === 0 ? pipeFailure : helperFailure(stderr, id, status))
    })
  })
}

// 只复制进度协议中的公开字段，即使一帧混入私有确认信息也不能交给页面。
function progress({ total, current, finished, version }, notify) {
  if (Number.isSafeInteger(total)) return notify({ total })
  if (typeof current === 'string') return notify({ current })
  if (typeof finished === 'string' && (version === null || typeof version === 'string')) notify({ finished, version })
}

async function readUpdate(stream, notify) {
  let receipt, malformed
  // 进度逐条转交，回执损坏也要排空管道并等助手结束后再释放串行通道。
  for await (const line of createInterface({ input: stream, crlfDelay: Infinity })) {
    if (malformed) continue
    try {
      const item = parseNativeReply(line)
      if (Object.hasOwn(item, 'value')) receipt = item
      else progress(item, notify)
    } catch (error) { malformed = error }
  }
  return { receipt, malformed }
}

export async function applyResources(root, input, { id, notify }) {
  const { child, done } = openStream(root, ['resource-update', 'desktop-apply'], { id, input, env: { SSMT4_RESOURCE_PROGRESS: '1' } })
  // 发布失败仍可携带已核实的磁盘状态，私有票据不会附在错误上。
  const { receipt, malformed } = await readUpdate(child.stdout, notify).catch(malformed => ({ malformed }))
  const error = await done
  if (error) throw Object.assign(error, { snapshot: receipt?.value })
  if (malformed) throw malformed
  if (!receipt) throw new Error('资源助手未交付回执。')
  return receipt
}

const helperCaptureFlags = new Set(['collectorIncomplete', 'relayUnavailable', 'relayTimeout', 'outputIncomplete',
  'rawOutputTruncated', 'rawOutputIncomplete'])
const helperCaptureCounts = new Set(['collectorDropped', 'relayDropped', 'relayRejected'])

function helperCaptureWarning({ kind, count }) {
  // 只允许协议内的分类与正计数，不向页面透传额外的助手字段。
  if (helperCaptureFlags.has(kind)) return { kind }
  if (helperCaptureCounts.has(kind) && Number.isSafeInteger(count) && count > 0) return { kind, count }
  if (kind === 'collectorDropped') return { kind }
}

function mergeCaptureWarnings(native, desktop) {
  const warnings = new Map()
  const helper = Array.isArray(native) ? native : []
  for (const value of helper) {
    const warning = helperCaptureWarning(value ?? {})
    if (warning) warnings.set(warning.kind, warning)
  }
  // 两层各自结算事件计数，唯一共有的 relayUnavailable 是不计数的标记。
  for (const warning of desktop) warnings.set(warning.kind, warning)
  return warnings.size ? { captureWarnings: Array.from(warnings.values()) } : {}
}

async function launchReply(stream) {
  // 即使回执异常也继续排空管道，不因观察端停止读取而截断运行中的游戏。
  const parts = []
  let size = 0
  const limit = 16 * 1024 * 1024
  for await (const part of stream) {
    size += part.length
    if (size <= limit) parts.push(part)
  }
  if (size <= limit) {
    try { return parseNativeReply(Buffer.concat(parts)) } catch { /* 提前退出可能只交付了 stderr。 */ }
  }
}

export async function launchGame(root, args, { id, env, writer }) {
  // 独立进程组和 fd 3 只用于真实启动。窗口关闭不应截断游戏及后置脚本。
  const { child, done } = openStream(root, args, { id, env, detached: true, log: Boolean(writer) })
  const logs = writer && drainGameLog(child.stdio[3], events => writer.request(externalBatch, { events }))
  const [error, reply, warnings] = await Promise.all([done, launchReply(child.stdout), logs])
  const extra = mergeCaptureWarnings(reply?.captureWarnings, warnings ?? [])
  if (error) throw Object.assign(error, extra)
  if (reply?.completed !== true) throw Object.assign(new Error('游戏助手回执无效。'), extra)
  delete reply.captureWarnings
  return Object.assign(reply, extra)
}
