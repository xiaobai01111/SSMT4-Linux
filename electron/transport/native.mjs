import { execFile } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { isAbsolute } from 'node:path'
import { promisify } from 'node:util'
import { helperPath } from './helper.mjs'
import { severeLogLevel } from './log/log-wire.mjs'

const execute = promisify(execFile)

// V8 的 JSON 语法错误可能引用回执正文；调用方仍单独校验业务回执的形状。
export function parseNativeReply(raw) {
  try { return JSON.parse(raw) } catch { throw new Error('原生助手返回了无效 JSON') }
}

// 单次请求只解析一份 JSON。需要逐字节核对的回执拒绝非法 UTF-8 和额外的 BOM。
const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
export async function requestNative(root, args, { hostOnly, ...options }, id) {
  // 只读救援只能复用本轮交付的绝对宿主路径，不查找开发或安装目录。
  const file = hostOnly ? process.env.SSMT4_HOST_BINARY : helperPath(root)
  if (hostOnly && (!file || !isAbsolute(file))) throw new Error('原生救援助手不可用')
  const { stdout } = await executeNative(file, args, { cwd: root, ...options }, id)
  return parseNativeReply(typeof stdout === 'string' ? stdout : utf8.decode(stdout))
}

export function helperEnv(id, overrides) {
  return { ...process.env, ...overrides, SSMT4_NATIVE_LOG_PIPE: '1', SSMT4_OPERATION_ID: id }
}

function parseHelperLine(line) {
  try { return JSON.parse(line) } catch { /* 跳过非协议输出，不把原文交给页面。 */ }
}

function nativeFailure(item) {
  // 警告也可能带原因，但不能用它覆盖本次操作的真实故障。
  if (severeLogLevel(item.level) && typeof item.cause === 'string') return item
}

function helperDetails(stderr, id) {
  let native, issue
  if (typeof id !== 'string') return { native }
  // 只接受本次操作最后一条原生错误；其后的普通 stderr 不能抹掉已收到的诊断。
  for (const line of String(stderr).slice(-65536).trimEnd().split('\n').reverse()) {
    const item = parseHelperLine(line)
    if (item?.operationId !== id) continue
    native ??= nativeFailure(item)
    issue ??= businessFailure(item)
    if (native && issue) break
  }
  return { native, ...issue }
}

function validParams(params) {
  return params !== null && typeof params === 'object' && !Array.isArray(params)
    && Object.values(params).every(value => typeof value === 'string')
}

// 错误码和参数会跨 IPC 用于界面翻译，不把非协议标识或任意对象交给页面。
function businessFailure({ kind, errorCode, errorParams }) {
  if (kind !== 'businessError' || typeof errorCode !== 'string' || !/^[A-Z][A-Z0-9_]*$/.test(errorCode)) return
  if (errorParams !== undefined && !validParams(errorParams)) return
  return { errorCode, errorParams }
}

export function helperFailure(stderr, id, status) {
  const details = helperDetails(stderr, id)
  const message = details.native?.cause || ('原生助手执行失败（' + status + '）')
  return Object.assign(new Error(message), details, { operationId: id, stderr: message })
}

export async function executeNative(file, args, options, id = randomUUID()) {
  try {
    const { input, env, ...settings } = options
    const result = execute(file, args, { ...settings, env: helperEnv(id, env) })
    if (result.child.stdin) {
      // 单次请求即使无正文也要发送 EOF，避免助手等待可选的上一轮回执。
      // 助手提前关闭读端时，以带诊断标识的退出结果为准。
      result.child.stdin.on('error', () => {})
      result.child.stdin.end(input)
    }
    return await result
  } catch (error) {
    // execFile.message 含完整命令行。只取有限的系统状态和 Rust 明确返回的诊断。
    const status = error.killed ? '超时或终止 ' + (error.signal ?? '') : error.signal ?? error.code
    throw helperFailure(error.stderr, id, status)
  }
}
