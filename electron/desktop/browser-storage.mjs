import { authorizedFrame, sameDocument } from '../shared/ipc.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { executeNative } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { isResourceBusy } from '../../src/shared/metadata-status.ts'

// 浏览器备份走独立窄通道，普通元数据 IPC 永远不接收存储值。
const channel = 'ssmt4:browser-storage'
const phases = new Set(['start', 'check', 'close'])
const sizeLimit = 16 * 1024 * 1024
const options = { encoding: 'utf8', maxBuffer: sizeLimit, timeout: 12000 }
const plain = value => value && Object.getPrototypeOf(value) === Object.prototype
// 普通角色带稳定键；仅观测时允许用通配角色声明某一类整体不可读。
const role = value => typeof value === 'string' && /^(?:bookmarks|mod-preferences|draft:(?:preview|game:[a-z0-9_-]{1,96}))$/.test(value)
const issueRole = value => role(value) || value === '*' || value === 'draft:*'
const value = v => v === null || (plain(v) && v.formatVersion === 1)
const keys = (input, expected) => plain(input) && Object.keys(input).length === expected.length && expected.every(key => Object.hasOwn(input, key))

// 写者回执只授权一项业务对象；观测请求携带并集及明确的读取失败分类。
function validRequest(action, input) {
  if (action === 'prepare') return keys(input, ['role', 'before', 'after']) && role(input.role) && value(input.before) && value(input.after)
  if (action === 'finish') return keys(input, ['role', 'change', 'actual']) && role(input.role) && value(input.actual)
    && (input.change === null || (typeof input.change === 'string' && /^[0-9a-f-]{36}$/.test(input.change)))
  return keys(input, ['records', 'unreadable', 'credentials']) && plain(input.records) && Object.entries(input.records).every(([key, record]) => role(key) && record !== null && value(record))
    && Array.isArray(input.unreadable) && input.unreadable.every(issueRole)
    && Array.isArray(input.credentials) && input.credentials.every(role)
}

// 静态入口与每个开发端口各有自己的真实存储上下文，不能借 URL 哈希切换档案。
export function storageOrigin(page) {
  const url = new URL(page)
  if (url.protocol === 'file:' && !url.hostname && !url.search && url.pathname.endsWith('/.output/public/index.html')) return 'file://'
  if (url.protocol === 'http:' && url.hostname === '127.0.0.1' && !url.username && !url.password
    && url.pathname === '/' && !url.search) return url.origin
  throw new Error('BROWSER_STORAGE_ORIGIN')
}

async function invoke(root, { args, input }, id) {
  const { stdout } = await executeNative(helperPath(root), ['ui-metadata', ...args], { ...options, cwd: root, input }, id)
  return JSON.parse(stdout)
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
  if (action === 'prepare' && (result?.change === null || typeof result?.change === 'string')) return { change: result.change }
  if (action === 'finish' && result?.ok === true) return { ok: true }
  throw new Error('浏览器存储写入回执无效')
}

// 仅投影状态标记，不把整份元数据报告交给浏览器存储调用方。
function observationReceipt(action, result) {
  if (result?.mode !== 'normal' && result?.mode !== 'recovery') throw new Error('浏览器存储观测回执无效')
  const mode = result.profileNeedsRecovery === true ? 'recovery' : 'normal'
  const resourcePending = action === 'start' && Array.isArray(result.items) && result.items.some(isResourceBusy)
  return { mode, ...(result.mode === 'recovery' && mode === 'normal' ? { needsAttention: true } : {}),
    ...(resourcePending ? { resourcePending: true } : {}) }
}

export function bindBrowserStorage(contents, page, { root, sessionId, onRecovery, native = invoke }) {
  const origin = storageOrigin(page)
  let start, waiting, closed = false, generation = 0
  // 完整导航作废握手和未决封存；站内路由变更仍是同一文档。
  contents.on('did-start-navigation', (event, _url, samePage, mainFrame) => {
    if (!(event.isMainFrame ?? mainFrame) || (event.isSameDocument ?? event.isInPlace ?? samePage)) return
    generation++
    start = undefined
    closed = false
    waiting?.resolve(false)
  })
  bindOperation(contents, { page, channel }, (event, action, payload, ...rest) => {
    const observing = phases.has(action)
    if (rest.length || (!observing && action !== 'prepare' && action !== 'finish') || !validRequest(action, payload)) return null
    // 请求世代覆盖助手执行和日志交付；换页后不能接收旧请求的回执。
    const request = { action, payload, event, generation }
    return {
      module: 'browser_storage', event: action, code: 'BROWSER_STORAGE', polling: observing,
      // 准备只登记意图，正常写入只在 finish 完成后记录。
      quiet: action === 'prepare',
      run: id => canSubmit(action) ? submit(request, id) : null,
      onFailure: (reply, error) => {
        if (!isCurrentDocument(request)) return null
        const operationId = reply.operationId ?? error?.operationId
        return operationId ? { operationId } : null
      },
    }
  })

  function isCurrentDocument(document) {
    return document.generation === generation && authorizedFrame(contents, page, document.event)
  }

  function canSubmit(action) {
    // check/close 只能回应主进程的当前请求；首次握手前不允许业务写入。
    if (closed) return false
    if (action === 'start') return !start
    if (phases.has(action)) return waiting?.phase === action
    return start === 'normal'
  }

  function helperArgs(action) {
    const phase = action === 'check' && waiting?.sample ? 'sample' : action
    return phases.has(action) ? ['browser-observe', sessionId, origin, phase] : [`browser-${action}`, sessionId, origin]
  }

  function resetFailedRequest(action) {
    // 先恢复握手和未决封存，再交付诊断；日志脱机不会让主进程继续等待。
    if (action === 'start') start = undefined
    if (phases.has(action)) waiting?.resolve(false)
  }

  async function submit(request, id) {
    const { action, payload } = request
    try {
      const input = JSON.stringify(payload)
      if (Buffer.byteLength(input) > sizeLimit) return null
      const response = Promise.resolve(native(root, { args: helperArgs(action), input }, id))
      // 同一份在途握手既阻止重复登记，也让关窗等到本轮原生回执。
      if (action === 'start') start = response
      const result = await response
      // 助手返回期间可能发生换页，新文档不能收到旧页的确认。
      if (!isCurrentDocument(request)) return null
      return phases.has(action) ? acceptObservation(action, result) : writeReceipt(action, result)
    } catch (error) {
      if (request.generation !== generation) return null
      resetFailedRequest(action)
      throw storageFault(error)
    }
  }

  function acceptObservation(action, result) {
    const reply = observationReceipt(action, result)
    if (action === 'start') {
      start = reply.mode
      if (start === 'recovery') onRecovery?.()
    } else {
      if (action === 'close') {
        // 页面已经等到在途写入完成，随后请 Chromium 刷盘再允许退出。
        contents.session.flushStorageData()
        closed = true
      }
      waiting?.resolve(true)
    }
    return reply
  }

  function attest(phase, sample = false) {
    if (closed) return Promise.resolve(true)
    if (phase === 'close' && start instanceof Promise) {
      const document = generation
      return start.then(() => generation === document && start === 'normal' && attest(phase), () => false)
    }
    if (!sessionId || contents.isDestroyed() || start !== 'normal' || !sameDocument(contents.mainFrame?.url, page)) return Promise.resolve(false)
    // 检查与关闭不能共用结果；后到的不同阶段等前一阶段完成再发请求。
    if (waiting) return waiting.phase === phase && waiting.sample === sample ? waiting.promise : waiting.promise.then(() => attest(phase, sample))
    let resolve
    const promise = new Promise(done => { resolve = done })
    const timer = setTimeout(() => waiting?.resolve(false), options.timeout + 1000)
    waiting = { phase, sample, promise, resolve: value => {
      waiting = undefined
      clearTimeout(timer)
      resolve(value)
    } }
    try { contents.send(`${channel}:close`, phase) } catch { waiting?.resolve(false) }
    return promise
  }
  return { close: () => attest('close'), check: (sample = false) => attest('check', sample) }
}
