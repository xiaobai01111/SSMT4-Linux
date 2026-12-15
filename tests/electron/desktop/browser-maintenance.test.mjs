import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { runInNewContext } from 'node:vm'

const page = 'http://127.0.0.1:6881/'
const profile = '/fixture/profile'
const paths = new Map()
const steps = []
const exited = Promise.withResolvers()
const app = Object.assign(new EventEmitter(), {
  setPath: (key, value) => paths.set(key, value),
  whenReady() {
    // 默认存储会话不能早于本轮档案的绑定。
    assert.deepEqual([...paths], [['userData', profile], ['sessionData', profile]])
    return Promise.resolve()
  },
  exit: code => exited.resolve(code),
  quit: () => exited.resolve(0),
})

const storage = {
  // 保存生产窗口设置的访问控制，稍后检查主文档和额外请求的实际结果。
  protocol: { handle(scheme, handler) { storage.scheme = scheme; storage.handle = handler } },
  webRequest: { onBeforeRequest(handler) { storage.before = handler } },
  setPermissionRequestHandler(handler) { this.requestPermission = handler },
  setPermissionCheckHandler(handler) { this.check = handler },
  flushStorageData() { steps.push('flush') },
}

class BrowserWindow {
  constructor({ show, webPreferences }) {
    // 维护窗口不能向用户展示空白页面，也不开通预加载脚本。
    assert.equal(show, false)
    assert.deepEqual(webPreferences, { sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false })
    this.webContents = Object.assign(new EventEmitter(), {
      setWindowOpenHandler: handler => assert.equal(handler().action, 'deny'),
      debugger: {
        attach: () => steps.push('attach'),
        sendCommand: async (name, options) => steps.push([name, options]),
      },
      // 执行真正的适配器。夹具不连接任何浏览器档案或用户数据库。
      executeJavaScript: script => runInNewContext(script, {
        location: { href: this.url },
        localStorage: { length: 0, getItem: () => null },
        indexedDB: { databases: async () => [] },
      }),
    })
  }

  async loadURL(address) {
    // 注入的适配器读取最后一次提交的地址，不能将初始空页当作业务源。
    steps.push(address)
    this.url = address
  }

  destroy() { steps.push('destroy') }
}

async function startMaintenance(t) {
  // 维护入口只在独立进程运行。本例结束后恢复原有档案变量。
  const key = 'SSMT4_BROWSER_MAINTENANCE_PROFILE'
  const original = process.env[key]
  process.env[key] = profile
  const input = JSON.stringify({ page, change: null })
  // 以两个分片传入私有请求，控制端仅替换此模块读取标准输入的接口。
  globalThis.maintenance = { app, BrowserWindow, session: { defaultSession: storage },
    createReadStream: () => [Buffer.from(input.slice(0, 7)), Buffer.from(input.slice(7))] }
  t.after(() => {
    delete globalThis.maintenance
    if (original === undefined) delete process.env[key]
    else process.env[key] = original
  })
  const hook = registerHooks({ resolve(name, context, next) {
    if (name === 'electron') return next('data:text/javascript,export const {app,BrowserWindow,session}=globalThis.maintenance', context)
    if (name === 'node:fs' && context.parentURL.endsWith('/browser-maintenance.mjs')) {
      return next('data:text/javascript,export const {createReadStream}=globalThis.maintenance', context)
    }
    return next(name, context)
  } })
  const output = process.stdout.write
  let reply
  // 保留测试运行器的输出，只有维护进程交付的快照需要回执。
  t.mock.method(process.stdout, 'write', function (chunk, ...args) {
    if (typeof chunk !== 'string' || !chunk.startsWith('{"records":')) return output.call(this, chunk, ...args)
    reply = JSON.parse(chunk)
    steps.push('reply')
    args[0]()
    return true
  })
  try { await import('../../../electron/entry/browser-maintenance.mjs') }
  finally { hook.deregister() }
  // 成功必须等到回执写完再退出，失败不应造成无期限等待。
  assert.equal(await exited.promise, 0)
  return reply
}

test('浏览器维护先隔离开发源并绕过服务工作线程，再销毁窗口、刷盘并交付完整快照', { timeout: 3000 }, async t => {
  assert.deepEqual(await startMaintenance(t), { records: {}, unreadable: [], credentials: [] })
  assert.deepEqual(steps, [
    'about:blank', 'attach', ['Network.enable', undefined], ['Network.setBypassServiceWorker', { bypass: true }],
    page, 'destroy', 'flush', 'reply',
  ])
  // 非主文档、写请求和设备权限不得放行。
  assert.equal(storage.scheme, 'http')
  const response = storage.handle({ method: 'GET', url: page })
  assert.equal(response.status, 200)
  const policy = response.headers.get('Content-Security-Policy')
  assert.match(policy, /default-src 'none'/)
  assert.equal(storage.handle({ method: 'POST', url: page }).status, 403)
  assert.equal(storage.check(), false)
  storage.requestPermission({}, 'media', allowed => assert.equal(allowed, false))
  storage.before({ url: page, resourceType: 'script' }, result => assert.equal(result.cancel, true))
  storage.before({ url: page, resourceType: 'mainFrame' }, result => assert.equal(result.cancel, false))
  app.emit('window-all-closed')

  // 对无效来源拒绝建窗。静态入口提交失配的前值时必须清理窗口，不能刷盘或报告成功。
  const { maintainBrowser } = await import('../../../src/windows/browserMaintenance.ts')
  steps.length = 0
  await assert.rejects(maintainBrowser(profile, { page: 'https://example.com/', change: null }), /BROWSER_STORAGE_ORIGIN/)
  assert.deepEqual(steps, [])
  const file = 'file:///fixture/.output/public/index.html'
  const change = { role: 'mod-preferences', before: { stale: true }, after: null }
  await assert.rejects(maintainBrowser(profile, { page: file, change }), /BROWSER_STORAGE/)
  assert.deepEqual(steps, [file, 'destroy'])
})
