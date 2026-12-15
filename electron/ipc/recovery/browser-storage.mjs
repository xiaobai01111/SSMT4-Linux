import { storageOrigin } from '../../../src/shared/browserStorage/desktop.ts'
import { sameDocument } from '../frame.mjs'
import { bindOperation } from '../request.mjs'
import { requestNative } from '../../transport/native.mjs'
import { documentPermit, exact, plain, ticketId } from './metadata-protocol.mjs'

// 浏览器备份走独立窄通道，普通元数据 IPC 永远不接收存储值。
const channel = 'ssmt4:browser-storage'
const phases = new Set(['start', 'check', 'close'])
const sizeLimit = 16 * 1024 * 1024
const options = { encoding: 'utf8', maxBuffer: sizeLimit, timeout: 12000 }
// 桥只接受短标识，禁止路径、URL 和控制字符。角色名称和数据版本由 Rust 核验。
const label = value => typeof value === 'string' && /^[a-z0-9:_-]{1,128}$/.test(value)
const record = value => value === null || plain(value)
const validChange = value => value === null || ticketId(value)

// 写入和观测的分帧不可混用，尤其不能把缺失的字段转成有意义的 null。
function validRequest(action, input) {
  if (action === 'data') return exact(input, ['role', 'edit']) && label(input.role) && record(input.edit)
  // 旧的两阶段浏览器写入只用于本地预览草稿。
  if ((action === 'prepare' || action === 'finish') && (typeof input?.role !== 'string' || !input.role.startsWith('draft:'))) return false
  if (action === 'prepare') return exact(input, ['role', 'before', 'after']) && label(input.role) && record(input.before) && record(input.after)
  if (action === 'finish') return exact(input, ['role', 'change', 'actual']) && label(input.role) && record(input.actual) && validChange(input.change)
  return exact(input, ['records', 'unreadable', 'credentials']) && plain(input.records)
    && Object.keys(input.records).every(label) && Array.isArray(input.unreadable) && Array.isArray(input.credentials)
}

function invoke(root, { args, input }, id) {
  return requestNative(root, ['ui-metadata', ...args], { ...options, input }, id)
}

function storageFault(error) {
  // 此通道的异常和回执也可能带有存储内容；只保留原生事件的标识和源码位置。
  const fault = new Error('浏览器存储请求失败')
  fault.operationId = error?.operationId
  if (error?.native) {
    const { level, module, event, code, operationId, target, file, line, durationMs } = error.native
    const cause = level === 'FATAL' ? '浏览器存储助手崩溃' : '浏览器存储助手执行失败'
    fault.native = { level, module, event, code, operationId, target, file, line, durationMs, message: cause, cause }
  }
  return fault
}

function writeReceipt(action, result) {
  if (action === 'data' && plain(result)) {
    if (typeof result.rejected === 'string') return { rejected: result.rejected }
    if (plain(result.value) || Array.isArray(result.value)) return { value: result.value, unprotected: result.unprotected === true }
  }
  if (action === 'prepare' && validChange(result?.change)) return { change: result.change }
  if (action === 'finish' && result?.ok === true) return { ok: true }
  throw new Error('浏览器存储写入回执无效')
}

// 仅投影状态标记，不把整份元数据报告交给浏览器存储调用方。
function observationReceipt(result) {
  if (result?.mode !== 'normal' && result?.mode !== 'recovery') throw new Error('浏览器存储观测回执无效')
  const reply = { mode: result.mode }
  // 即使与旧版助手混用也只能转发约定的布尔标记，不透传任何报告正文。
  for (const key of ['needsAttention', 'resourcePending']) {
    if (result[key] === true) reply[key] = true
  }
  return reply
}

export function bindBrowserStorage(contents, page, { root, sessionId, onRecovery, onClosed, native = invoke }) {
  const origin = storageOrigin(page)
  let start, waiting, closed = false
  // 完整导航作废握手和未决封存；站内路由变更仍是同一文档。
  const permit = documentPermit(contents, page, () => {
    start = undefined
    closed = false
    waiting?.resolve(false)
  })
  bindOperation(contents, { page, channel }, (event, action, payload, ...rest) => {
    const observing = phases.has(action)
    if (rest.length || (!observing && !['prepare', 'finish', 'data'].includes(action)) || !validRequest(action, payload)) return null
    // 请求世代覆盖助手执行和日志交付；换页后不能接收旧请求的回执。
    const current = permit(event)
    if (!current() || !canSubmit(action)) return null
    const slot = observing && action !== 'start' ? waiting : null
    return {
      module: 'browser_storage', event: action, code: 'BROWSER_STORAGE', polling: observing,
      // 准备只登记意图，正常写入只在 finish 完成后记录。
      quiet: action === 'prepare',
      run: id => submit({ action, payload, current, slot }, id),
      onFailure: (reply, error) => {
        if (!current()) return null
        const operationId = reply.operationId ?? error?.operationId
        return operationId ? { operationId } : null
      },
    }
  })

  function canSubmit(action) {
    // check/close 只能回应主进程的当前请求；首次握手前不允许业务写入。
    if (closed) return false
    if (action === 'start') return !start
    if (phases.has(action)) return waiting?.phase === action && !waiting.submitted
    return start?.mode === 'normal'
  }

  function helperArgs(action) {
    // 来源和会话由首次绑定固定，采样标识也只能来自主进程发起的观测。
    const phase = action === 'check' && waiting?.sample ? 'sample' : action
    return phases.has(action) ? ['browser-window', sessionId, origin, phase] : [`browser-${action}`, sessionId, origin]
  }

  function transmit({ action, current, slot }, input, id) {
    if (slot) slot.submitted = true
    const response = Promise.resolve(native(root, { args: helperArgs(action), input }, id))
    // 同一份在途握手既阻止重复登记，也让关窗等到本轮原生回执。
    if (action === 'start') start = { response, current }
    return response
  }

  async function submit(request, id) {
    // 一次观测只允许一份答复；超时后迟到的助手回执不能完成下一次请求。
    const { action, payload, current, slot } = request
    const live = () => current() && (!slot || slot === waiting)
    try {
      const input = JSON.stringify(payload)
      if (Buffer.byteLength(input) > sizeLimit) return null
      const result = await transmit(request, input, id)
      // 助手返回期间可能发生换页，新文档不能收到旧页的确认。
      if (!live()) return null
      return phases.has(action) ? acceptObservation(action, result) : writeReceipt(action, result)
    } catch (error) {
      if (!live()) return null
      if (action === 'start') start = undefined
      slot?.resolve(false)
      throw storageFault(error)
    }
  }

  function acceptObservation(action, result) {
    const reply = observationReceipt(result)
    if (action === 'start') {
      start = { mode: reply.mode }
      // 重启只接受首次握手的原生控制位，页面回执没有这个字段。
      if (result.restart === true) onRecovery?.()
    } else {
      if (action === 'close') {
        // 页面已经等到在途写入完成，随后请 Chromium 刷盘再允许退出。
        onClosed()
        closed = true
      }
      waiting?.resolve(true)
    }
    return reply
  }

  function attest(phase, sample = false) {
    if (closed) return Promise.resolve(true)
    if (phase === 'close' && start?.response) {
      const { response, current } = start
      return response.then(() => current() && start?.mode === 'normal' && attest(phase), () => false)
    }
    if (!sessionId || contents.isDestroyed() || start?.mode !== 'normal' || !sameDocument(contents.mainFrame?.url, page)) return Promise.resolve(false)
    // 检查与关闭不能共用结果；后到的不同阶段等前一阶段完成再发请求。
    if (waiting) return waiting.phase === phase && waiting.sample === sample ? waiting.promise : waiting.promise.then(() => attest(phase, sample))
    const { promise, resolve } = Promise.withResolvers()
    const timer = setTimeout(() => waiting?.resolve(false), options.timeout + 1000)
    waiting = { phase, sample, promise, resolve: value => {
      waiting = undefined
      clearTimeout(timer)
      resolve(value)
    } }
    try { contents.send(`${channel}:close`, phase) } catch { waiting?.resolve(false) }
    return promise
  }
  return {
    close: () => attest('close'), check: (sample = false) => attest('check', sample),
    context: () => !closed && start?.mode === 'normal' ? { session: sessionId, origin } : undefined,
  }
}
