import { EventEmitter } from 'node:events'

export const app = new EventEmitter()
export const nativeTheme = new EventEmitter()
let desktop

function nativeEvent() {
  return { defaultPrevented: false, preventDefault() { this.defaultPrevented = true } }
}

export function prepareElectron(root, options = {}) {
  // Electron 的就绪、装载和排空是不同阶段，测试可以逐个释放，不依赖定时器碰运气。
  desktop = {
    paths: new Map(), ready: Promise.withResolvers(), loaded: Promise.withResolvers(), exited: Promise.withResolvers(),
    draining: Promise.withResolvers(), logged: [], registered: [], options,
    browserClosing: Promise.withResolvers(), browserPhases: [],
    browserFlushes: 0,
    quitting: false,
    // 窗口和主题事件在同一主进程派发；不同场景不能继承旧的窗口监听。
  }
  app.removeAllListeners()
  nativeTheme.removeAllListeners()
  nativeTheme.shouldUseDarkColors = false
  desktop.root = root
  return desktop
}

Object.assign(app, {
  // 记录实际 profile 路径，而不是预先填入预期值。
  getAppPath: () => desktop.root,
  commandLine: { getSwitchValue: key => key === 'user-data-dir' ? desktop.options.profile : '' },
  setPath: (key, value) => desktop.paths.set(key, value),
  getPath: key => desktop.paths.get(key),
  whenReady: () => desktop.ready.promise,
  exit(code) { desktop.exited.resolve(code) },
  quit() {
    const event = nativeEvent()
    if (this.emit('before-quit', event) && event.defaultPrevented) return
    desktop.quitting = true
    if (desktop.window) desktop.window.requestClose()
    else this.emit('will-quit', nativeEvent())
  },
})

export class Socket extends EventEmitter {
  constructor() {
    super()
    desktop.shutdownPipe = this
  }

  unref() {}
  destroy() {}
}

export class BrowserWindow extends EventEmitter {
  constructor(options) {
    super()
    // IPC 注册留给真实主进程；夹具只保存 Electron 按窗口分配的回调。
    this.options = options
    this.handlers = new Map()
    this.ipcEvents = new Map()
    // 这些是本轮窗口的协议注册面，不进行外部网络或磁盘读取。
    this.webContents = Object.assign(new EventEmitter(), {
      session: { protocol: { handle() {}, unhandle() {} }, webRequest: { onBeforeRequest() {} },
        flushStorageData() { desktop.browserFlushes++ } },
      ipc: { handle: (name, handler) => this.handlers.set(name, handler), on: (name, listener) => this.ipcEvents.set(name, listener) },
      setWindowOpenHandler() {},
      isDestroyed: () => this.isDestroyed(),
      send: async (channel, phase) => {
        if (channel !== 'ssmt4:browser-storage:close') return
        desktop.browserPhases.push(phase)
        if (phase === 'close') {
          desktop.browserClosing.resolve()
          await desktop.options.holdBrowserClose
        }
        await this.invoke('browser-storage', phase, { records: {}, unreadable: [], credentials: [] })
      },
    })
    desktop.window = this
  }

  setMenu() {}
  setMenuBarVisibility() {}
  setBackgroundColor(value) { this.color = value }
  setTitleBarOverlay(value) { this.overlay = value }
  isDestroyed() { return desktop.window !== this }

  requestClose() {
    // 窗口生命周期可以取消关闭；仅真实销毁后才清除当前窗口。
    const event = nativeEvent()
    this.emit('close', event)
    if (event.defaultPrevented) {
      desktop.quitting = false
      return
    }
    // Electron 在 close 回调返回后才卸载页面；取消外层 close 也会重置退出状态。
    setImmediate(() => {
      this.emit('closed')
      desktop.window = undefined
      if (desktop.quitting) app.emit('will-quit', nativeEvent())
      else app.emit('window-all-closed')
    })
  }

  async loadURL(url) {
    // 提交实际窗口 URL 之后，IPC 事件才能来自本窗口的主文档。
    this.webContents.mainFrame = { url }
    if (desktop.options.loadFailure) throw desktop.options.loadFailure
    if (this.handlers.has('ssmt4:browser-storage')) {
      const snapshot = { records: {}, unreadable: [], credentials: [] }
      await this.invoke('browser-storage', 'start', snapshot)
    }
    desktop.loaded.resolve(this)
  }

  // 事件从已装载的页关联到自己的主帧，不能用无来源参数绕过授权。
  invoke(name, ...args) {
    const sender = this.webContents
    return this.handlers.get('ssmt4:' + name)({ sender, senderFrame: sender.mainFrame }, ...args)
  }

  emitIpc(name, ...args) {
    const sender = this.webContents
    const listener = this.ipcEvents.get('ssmt4:' + name)
    // 单向 IPC 不从窗口处理器的返回值生成回复。
    return listener({ sender, senderFrame: sender.mainFrame }, ...args)
  }
}

export const nativeImage = { createFromPath: () => ({ resize: () => ({}) }) }
export const Menu = { buildFromTemplate: template => template }
export const protocol = { registerSchemesAsPrivileged: schemes => { desktop.registered = schemes } }
export const shell = { openExternal: async () => {}, openPath: async () => '' }
export const dialog = { showOpenDialog: async () => ({ canceled: true, filePaths: [] }) }
// 启动恢复窗口不需要显示器信息；误调用时不能读到真实桌面。
export const screen = { getPrimaryDisplay: () => { throw new Error('启动恢复测试不应读取主屏') } }
export const crashReporter = {}
export class Tray extends EventEmitter {}

// 只替换日志协议的传输端；启动代码仍使用真实重连、排空和记录路由。
export async function openLogChannel() {
  const run = desktop
  const record = async event => { run.logged.push(event) }
  return {
    sessionId: 'main-fixture-session', electron: record, native: record, send: record,
    // 日志排空可被宿主延迟，只有释放后才应退出或重启。
    close: async () => {
      run.draining.resolve()
      await run.options.holdClose
    },
  }
}
