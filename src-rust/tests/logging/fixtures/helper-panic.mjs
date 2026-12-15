// Rust 子进程执行真实启动钩子；只替换日志写者的接收端，验证窗口回执与转交次数。
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { observeOperation } from '../../../../electron/ipc/request.mjs'
import { executeNative, helperEnv, helperFailure } from '../../../../electron/transport/native.mjs'
import { attachDiagnostics } from '../../../../electron/transport/log/operation.mjs'

const [binary, testName, source] = process.argv.slice(2)
// Rust 测试框架的捕获会重定向默认 hook；关闭它以观测真实子进程 stderr。
const args = ['--exact', testName, '--nocapture']
// 如果 panic 锁住 stderr，测试仍应在普通助手的退出时限内失败。
const limits = { timeout: 3000, maxBuffer: 4096 }
const modeKey = 'SSMT4_TEST_HELPER_PANIC'

async function checkDelivery(mode, cause) {
  const contents = {}
  const native = []
  const electron = []
  // 两个入口分开统计，防止原生事件被通用 Electron 错误替换或重复记录。
  attachDiagnostics(contents, { native: event => native.push(event), electron: event => electron.push(event) })
  let id
  const reply = await observeOperation(contents, {
    module: 'preferences', event: 'read', code: 'READ_PREFERENCES',
    // executeNative 只在真实子进程失败后把 stderr 交给生产解析器。
    run(operationId) {
      id = operationId
      return executeNative(binary, args, { ...limits, env: { [modeKey]: mode } }, id)
    },
  })
  assert.equal(reply.operationId, id)
  // 回执只给独立编号与失败标识，原始崩溃原因仅交给日志写者。
  assert.equal(reply.error, 'IPC_REQUEST_FAILED')
  assert.deepEqual(electron, [])
  assert.equal(native.length, 1)
  const [event] = native
  assert.equal(event.operationId, id)
  assert.equal(event.level, 'FATAL')
  assert.equal(event.code, 'RUST_PANIC')
  assert.equal(event.cause, cause)
  assert.equal(event.file, source)
  assert(Number.isInteger(event.line) && event.line > 0)
}

function panicStderr(env) {
  const result = spawnSync(binary, args, { ...limits, encoding: 'utf8', env: { ...env, [modeKey]: 'plain' } })
  if (result.error) throw result.error
  assert.equal(result.status, 101)
  return result.stderr
}

function checkUnmarked(id) {
  // 缺少任一标记或编号非法时，仍由 CLI 默认 hook 报告，不可将原文作为界面错误。
  for (const field of ['SSMT4_NATIVE_LOG_PIPE', 'SSMT4_OPERATION_ID']) {
    const env = helperEnv(id)
    delete env[field]
    checkRawFallback(panicStderr(env), id)
  }
  checkRawFallback(panicStderr(helperEnv('invalid')), id)
}

function checkRawFallback(stderr, id) {
  // 原始 stderr 仅供观察 CLI 行为，桌面只获得有限的系统退出状态。
  assert.match(stderr, /panicked at.*\n测试助手异常/)
  assert.doesNotMatch(stderr, /RUST_PANIC/)
  const failure = helperFailure(stderr, id, 101)
  assert.equal(failure.native, undefined)
  assert.equal(failure.message, '原生助手执行失败（101）')
}

function checkWrongId(id) {
  const wrong = randomUUID()
  const stderr = panicStderr(helperEnv(wrong))
  assert.equal(helperFailure(stderr, wrong, 101).native.operationId, wrong)
  // 有原因的 WARNING 仍不是失败；另一请求真正的 panic 也不能冒用当前编号。
  const warning = JSON.stringify({ operationId: id, level: 'WARNING', cause: '测试警告' })
  assert.equal(helperFailure(`${stderr}\n${warning}`, id, 101).native, undefined)
  assert.equal(helperFailure(stderr, undefined, 101).native, undefined)
}

// 每次执行启动独立进程，不共享全局 hook 或已提交状态。
await checkDelivery('locked', '测试助手异常')
await checkDelivery('non-string', 'Rust panic 无可用文本')
const id = randomUUID()
checkUnmarked(id)
checkWrongId(id)
