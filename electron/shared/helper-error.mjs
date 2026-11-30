import { execFile } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { promisify } from 'node:util'

const execute = promisify(execFile)

export function helperEnv(id, overrides) {
  return { ...process.env, ...overrides, SSMT4_NATIVE_LOG_PIPE: '1', SSMT4_OPERATION_ID: id }
}

function helperDetails(stderr, id) {
  let native, issue
  // 只接受本次操作最后一条原生错误；其后的普通 stderr 不能抹掉已收到的诊断。
  for (const line of String(stderr).slice(-65536).trimEnd().split('\n').reverse()) {
    try {
      const item = JSON.parse(line)
      if (item?.operationId !== id) continue
      if (!native && item.level === 'ERROR' && typeof item.cause === 'string') native = item
      if (!issue && item.kind === 'businessError') issue = businessFailure(item)
      if (native && issue) break
    } catch { /* 跳过非协议输出，不把原文交给页面。 */ }
  }
  return { native, ...issue }
}

// 错误码和参数会跨 IPC 用于界面翻译，不把非协议标识或任意对象交给页面。
function businessFailure({ errorCode, errorParams }) {
  if (typeof errorCode !== 'string' || !/^[A-Z][A-Z0-9_]*$/.test(errorCode)) return
  if (errorParams !== undefined && (!errorParams || typeof errorParams !== 'object'
    || Array.isArray(errorParams) || Object.values(errorParams).some(value => typeof value !== 'string'))) return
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
    if (input !== undefined) {
      // 私密输入只走管道。助手提前关闭读端时，以带诊断标识的退出结果为准。
      result.child.stdin.on('error', () => {})
      result.child.stdin.end(input)
    }
    return await result
  } catch (error) {
    // execFile.message 含完整命令行。只取有限的系统状态和 Rust 明确返回的诊断。
    const status = error.killed ? '超时或终止 ' + (error.signal ?? '') : error.signal ?? error.code
    const failure = helperFailure(error.stderr, id, status)
    failure.stderr = failure.message + ' [诊断 ' + id + ']'
    throw failure
  }
}
