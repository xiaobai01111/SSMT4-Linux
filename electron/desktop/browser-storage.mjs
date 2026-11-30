import { authorizedFrame, sameDocument } from '../shared/ipc.mjs'
import { executeNative } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'

// 浏览器备份走独立窄通道，普通元数据 IPC 永远不接收存储值。
const channel = 'ssmt4:browser-storage'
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

async function invoke(root, args, input) {
  const { stdout } = await executeNative(helperPath(root), ['ui-metadata', ...args], { ...options, cwd: root, input })
  return JSON.parse(stdout)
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
  contents.ipc.handle(channel, async (event, action, payload, ...rest) => {
    if (rest.length || closed || !authorizedFrame(contents, page, event)) return null
    if (!['start', 'check', 'close', 'prepare', 'finish'].includes(action) || !validRequest(action, payload)) return null
    // check/close 只能回应主进程的当前请求；首次握手前不允许业务写入。
    if ((action === 'start' && start) || ((action === 'check' || action === 'close') && waiting?.phase !== action)
      || ((action === 'prepare' || action === 'finish') && start !== 'normal')) return null
    const observing = ['start', 'check', 'close'].includes(action)
    const current = generation
    const request = observing ? ['browser-observe', sessionId, origin, action] : [`browser-${action}`, sessionId, origin]
    try {
      const input = JSON.stringify(payload)
      if (Buffer.byteLength(input) > sizeLimit) return null
      // 挂起标志在调用原生前设置，防止重复握手并行建立恢复头。
      if (action === 'start') start = 'pending'
      const result = await native(root, request, input)
      // 助手返回期间可能发生换页，新文档不能收到旧页的确认。
      if (current !== generation || !authorizedFrame(contents, page, event)) return null
      if (!observing) return action === 'prepare' ? { change: result.change } : { ok: result.ok === true }
      if (!['normal', 'recovery'].includes(result.mode)) return null
      if (action === 'start') start = result.mode
      else {
        if (action === 'close') {
          // 页面已经等到在途写入完成，随后请 Chromium 刷盘再允许退出。
          contents.session.flushStorageData()
          closed = true
        }
        waiting?.resolve(true)
      }
      if (action === 'start' && result.mode === 'recovery') onRecovery?.()
      return { mode: result.mode }
    } catch (error) {
      // 助手错误不等于有效的空快照；诊断号可交给页面，载荷和原始错误不公开。
      if (current !== generation) return null
      if (action === 'start') start = undefined
      if (observing) waiting?.resolve(false)
      return error.operationId ? { operationId: error.operationId } : null
    }
  })

  function attest(phase) {
    if (closed) return Promise.resolve(true)
    if (!sessionId || contents.isDestroyed() || start !== 'normal' || !sameDocument(contents.mainFrame?.url, page)) return Promise.resolve(false)
    // 检查与关闭不能共用结果；后到的不同阶段等前一阶段完成再发请求。
    if (waiting) return waiting.phase === phase ? waiting.promise : waiting.promise.then(() => attest(phase))
    let resolve
    const promise = new Promise(done => { resolve = done })
    const timer = setTimeout(() => waiting?.resolve(false), options.timeout + 1000)
    waiting = { phase, promise, resolve: value => {
      waiting = undefined
      clearTimeout(timer)
      resolve(value)
    } }
    try { contents.send(`${channel}:close`, phase) } catch { waiting?.resolve(false) }
    return promise
  }
  return { close: () => attest('close'), check: () => attest('check') }
}
