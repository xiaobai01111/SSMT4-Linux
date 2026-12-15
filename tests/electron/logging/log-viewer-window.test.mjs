import { bindLogViewer } from '../../../electron/ipc/diagnostics/live-log.mjs'
import { bindDesktopDiagnostics } from '../../../electron/ipc/diagnostics/bindings.mjs'
import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { registerHooks } from 'node:module'
import test from 'node:test'

function makeContents(url) {
  // 每个窗口保存自己的 IPC 注册，跨窗口同名通道不会互相覆盖。
  const handlers = new Map()
  const contents = Object.assign(new EventEmitter(), {
    mainFrame: { url }, handlers,
    ipc: { handle: (...args) => handlers.set(...args), removeHandler: key => handlers.delete(key) },
  })
  return contents
}

class ViewerWindow extends EventEmitter {
  // Electron 的 loadURL 由测试控制完成时机，未就绪的窗口仍能被关闭。
  loading = Promise.withResolvers()
  focusCount = 0
  loads = []
  destroyed = false
  // 加载前沿用空文档，不能把查看器误当成应用窗口来授权。
  webContents = Object.assign(makeContents('about:blank'), {
    setWindowOpenHandler() {},
    isDestroyed: () => this.destroyed,
  })

  loadURL(url) {
    this.loads.push(url)
    this.webContents.mainFrame.url = url
    return this.loading.promise
  }
  destroy() {
    // Electron 发 closed 时 WebContents 已经销毁，订阅清理不能再访问 IPC。
    this.destroyed = true
    this.emit('closed')
  }
  isDestroyed() { return this.destroyed }
  isMinimized() { return false }
  setMenu() {}
  show() {}
  focus() { this.focusCount++ }
}

async function viewerFixture(t) {
  const windows = [], links = []
  // 仅替换 Electron 窗口端口，使用主进程真实注册的处理器与订阅器。
  globalThis.diagnosticsElectron = {
    app: { getAppPath: () => '/fixture' }, crashReporter: {}, dialog: {}, shell: { openExternal: async url => links.push(url) },
    BrowserWindow: class extends ViewerWindow {
      constructor(options) { super(); this.options = options; windows.push(this) }
    },
  }
  t.after(() => { delete globalThis.diagnosticsElectron })
  const source = 'export const { app, BrowserWindow, crashReporter, dialog, shell } = globalThis.diagnosticsElectron'
  const hooks = registerHooks({
    resolve(name, context, next) {
      return next(name === 'electron' ? 'data:text/javascript,' + encodeURIComponent(source) : name, context)
    },
  })
  // 仅导入生产入口时拦截 Electron；其余依赖沿用 Node 正常解析。
  let diagnosticPorts
  try { ({ diagnosticPorts } = await import('../../../src/windows/ports.ts')) }
  finally { hooks.deregister() }
  const page = new URL('file:///fixture/index.html')
  const contents = makeContents(page.href)
  const owner = Object.assign(new EventEmitter(), { webContents: contents })
  // 启动与取消计数由绑定的真实订阅生命周期驱动，不由测试手动重置。
  const subscriptions = { opened: 0, closed: 0 }
  const logger = { onWriter: () => { subscriptions.opened++; return () => { subscriptions.closed++ } } }
  let language = 'en'
  const ports = diagnosticPorts({ window: owner, page, appearance: { language: () => language } }, {
    subscribe: (target, viewerPage) => bindLogViewer(target, { page: viewerPage, writer: logger }),
  })
  bindDesktopDiagnostics(contents, page, { logger, ...ports })
  const invoke = contents.handlers.get('ssmt4:diagnostics:open-viewer')
  const showViewer = (...args) => invoke({ sender: contents, senderFrame: contents.mainFrame }, ...args)
  return { windows, owner, showViewer, subscriptions, links, setLanguage: value => { language = value } }
}

function checkLocale(viewer, language) {
  const title = language === 'en' ? 'Log viewer' : '日志查看器'
  assert.equal(viewer.options.title, title)
  // 标题与预加载参数必须来自同一份语言快照，且不向查看器传入其他页面词条。
  const { additionalArguments } = viewer.options.webPreferences
  const [languageArg, messagesArg] = additionalArguments
  assert.equal(languageArg, `--ssmt4-log-language=${language}`)
  assert.ok(messagesArg.startsWith('--ssmt4-log-messages='))
  const messages = JSON.parse(decodeURIComponent(messagesArg.slice('--ssmt4-log-messages='.length)))
  assert.equal(messages['logViewer.title'], title)
  assert.equal(messages['logViewer.live.missed'], language === 'en' ? '{count} events missed' : '已错过 {count} 条记录')
  assert.ok(Object.keys(messages).every(key => key.startsWith('logViewer.')))
}

function checkPermissions({ options: { webPreferences }, webContents: { handlers } }) {
  assert.equal(webPreferences.sandbox, true)
  assert.equal(webPreferences.contextIsolation, true)
  assert.equal(webPreferences.nodeIntegration, false)
  assert.equal(webPreferences.devTools, false)
  // 查看器绑定两种独立的读取入口，不接管主页面的设置或游戏配置权限。
  assert.equal(handlers.has('ssmt4:diagnostics:live-page'), true)
  assert.equal(handlers.has('ssmt4:diagnostics:history'), true)
  assert.equal(handlers.has('ssmt4:diagnostics:storage-policy'), false)
  assert.equal(handlers.has('ssmt4:diagnostics:set-storage-policy'), false)
  assert.equal(handlers.has('ssmt4:game-profile'), false)
}

function checkNavigation(contents, links) {
  const blocked = []
  const navigate = (name, url) => contents.emit(name, { url, isMainFrame: true, preventDefault: () => blocked.push(url) })
  // 同一文档可切换路由，只有明确支持的文档链接才交给浏览器。
  navigate('will-navigate', contents.mainFrame.url + '#/settings')
  navigate('will-redirect', 'https://example.org/')
  navigate('will-navigate', 'https://user@nuxt.com/')
  navigate('will-navigate', 'https://nuxt.com/docs')
  assert.deepEqual(blocked, ['https://example.org/', 'https://user@nuxt.com/', 'https://nuxt.com/docs'])
  assert.deepEqual(links, ['https://nuxt.com/docs'])
}

test('两处无参数入口共用全局查看器，关闭中的加载不影响新窗口', async t => {
  const { windows, owner, showViewer, subscriptions, links, setLanguage } = await viewerFixture(t)
  checkNavigation(owner.webContents, links)
  // 主窗口与查看器的通道权限必须各自注册，不能通过任一窗口访问另一窗口的功能。
  assert.equal(owner.webContents.handlers.has('ssmt4:diagnostics:storage-policy'), true)
  assert.equal(owner.webContents.handlers.has('ssmt4:diagnostics:set-storage-policy'), true)
  assert.equal(owner.webContents.handlers.has('ssmt4:diagnostics:live-page'), false)
  assert.equal(owner.webContents.handlers.has('ssmt4:diagnostics:history'), false)
  // 首次页面尚未就绪时合并连续点击，不建立第二个窗口或订阅。
  const pending = [showViewer(), showViewer()]
  const [viewer] = windows
  assert.equal(windows.length, 1)
  checkLocale(viewer, 'en')
  assert.deepEqual(subscriptions, { opened: 1, closed: 0 })
  checkPermissions(viewer)
  viewer.loading.resolve()
  for (const reply of await Promise.all(pending)) assert.equal(reply.ok, true)
  assert.equal(viewer.focusCount, 2)
  // 语言偏好变化只影响之后创建的窗口，不能让现存查看器重载。
  setLanguage('zh-CN')
  await showViewer()
  assert.equal(viewer.focusCount, 3)
  assert.equal(viewer.loads.length, 1)
  checkLocale(viewer, 'en')
  assert.deepEqual(subscriptions, { opened: 1, closed: 0 })

  // 旧窗口关闭后才返回加载失败，新窗口仍能加载和聚焦。
  viewer.destroy()
  const closing = showViewer()
  const stale = windows[1]
  stale.destroy()
  const reopening = showViewer()
  const current = windows[2]
  checkLocale(current, 'zh-CN')
  stale.loading.reject(new Error('旧查看器加载中止'))
  assert.equal((await closing).ok, false)
  current.loading.resolve()
  assert.equal((await reopening).ok, true)
  assert.equal(stale.focusCount, 0)
  assert.equal(current.focusCount, 1)
  // 主窗口结束时，仍打开的查看器和宿主订阅也必须一起释放。
  owner.emit('closed')
  assert.equal(current.destroyed, true)
  assert.deepEqual(subscriptions, { opened: 3, closed: 3 })
})
