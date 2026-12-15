import type { DesktopBridge, DesktopLog, Downloads, Failure, Operations, WindowControl, WindowSession } from './contracts.ts'
import type { Preferences } from '../desktop/preferences.ts'
import type { RuntimeSnapshot } from '../shared/toml.ts'
import { windowPorts } from './ports.ts'
import { localLogLine } from '../shared/logFields.ts'
import { app, crashReporter, dialog, protocol } from 'electron'
import { configureMinidumps } from './minidump.ts'
import { createMainWindow } from './mainWindow.ts'

// 两个前端读口来自同一批正文，旧读口维持工具列表原来的形状。
function windowDeclarations(modules: RuntimeSnapshot) {
  const { modulePaths, data } = modules
  const toolSettings = data.toolSettings as { tools?: unknown[] } | undefined
  const legacy = { modulePaths, ...data, ...(toolSettings ? { toolSettings: toolSettings.tools } : {}) }
  return { modules, legacy }
}

// 主进程的窗口状态在每次启动时独立创建；所有原生请求通过入口注入的端口。
export function startApplication(bridge: DesktopBridge) {
  const { openDesktopLog, prepareMinidump, accessPreferences, gameMediaScheme } = bridge
  const loadFailure = { event: 'window_load_failed', code: 'ELECTRON_LOAD_WINDOW', message: '装载桌面窗口失败' }
  const preferencesFailure = { event: 'preferences_failed', code: 'ELECTRON_PREFERENCES', message: '读写界面偏好失败' }
  const downloadShutdownFailure = { event: 'download_shutdown_failed', code: 'ELECTRON_DOWNLOAD_SHUTDOWN', message: '下载中心未正常关闭' }
  // 在 Chromium 就绪和日志助手取得目录租约之前确定本次使用的布局。
  const startup = new AbortController()
  let logger: DesktopLog
  let windowLifecycle: ReturnType<typeof createMainWindow>['lifecycle'] | undefined
  let control: WindowControl
  let startupStorage: WindowSession
  let quitRequested = false
  let shuttingDown = false
  let fatalReport: Promise<void> | undefined
  let exitCode = 0
  let transportFaultReported = false
  let opening: Promise<DesktopLog> | undefined
  let downloads: Downloads
  let browserStorage: ReturnType<DesktopBridge['connectMainWindow']>
  let closingBrowser: Promise<void> | undefined
  let browserClosed: boolean | undefined

  function loggingChannel() {
    opening ??= openDesktopLog(app.getAppPath(), startup.signal, reportTransportFault)
    return opening
  }

  function requestQuit() {
    if (quitRequested) return
    quitRequested = true
    // before-quit 等待真实页面封存；页面卸载后才排空下载和日志。
    app.quit()
  }

  function configureProfile() {
    startupStorage = bridge.openMetadataSession()
    const { profile } = startupStorage
    if (app.commandLine.getSwitchValue('user-data-dir') !== profile) throw new Error('Chromium 档案与原生回执不符')
    app.setPath('userData', profile)
    app.setPath('sessionData', profile)
  }

  function restartForStorage() {
    // 宿主等待 Chromium、下载服务和日志关闭后再进入下一轮。
    if (quitRequested) return
    control.restart()
    requestQuit()
  }

  function reportTransportFault() {
    if (transportFaultReported) return
    transportFaultReported = true
    // 日志故障不是业务故障；窗口和正在运行的游戏继续工作。
    // 写者已不可用；固定提示不走同一个失败通道。
    console.error(localLogLine('ERROR', 'electron', '原生日志通道不可用'))
  }

  // 和错误共用宿主队列及关闭屏障；日志写入失败不能改变业务回执或触发重复安装。
  function operations(module: string): ReturnType<Operations> {
    return async (level, event, message) => {
      // 已进入排空阶段时不再接收新事件，避免迟到的助手回执被误报为通道故障。
      if (shuttingDown) return
      try { await logger.electron({ level, module, event, message }) } catch { reportTransportFault() }
    }
  }

  async function recordFailure(context: Failure, error: unknown) {
    try {
      // 原始原因和堆栈交给宿主编码成统一单行文本。
      const cause = error instanceof Error ? error.message : String(error)
      const stack = error instanceof Error ? error.stack : undefined
      // Promise 允许拒绝任意值。只有带明确标识的异常才能沿用原生诊断号。
      const detail = error && typeof error === 'object' ? error : undefined
      const operationId = detail && 'operationId' in detail && typeof detail.operationId === 'string' ? detail.operationId : undefined
      if (detail && 'native' in detail && detail.native) await logger.native(detail.native)
      else await logger.electron({ level: 'ERROR', module: 'electron', ...context, cause, stack, operationId })
    } catch {
      reportTransportFault()
    }
  }

  async function openWindow(initial?: Preferences) {
    if (quitRequested) return
    // 主窗口只读握手选定的声明；救援才读取随包资源。正常回执出错时直接中止启动。
    const snapshot = startupStorage.runtimeSnapshot
      ? await bridge.readRuntime(app.getAppPath())
      : (await import('../shared/runtimeDeclarations.ts')).windowRuntimeSnapshot()
    if (quitRequested) return
    // 分配封存句柄后才加载页面；页面启动握手可能在 loadURL 返回前触发退出。
    const quitting = () => quitRequested
    const view = createMainWindow({
      session: startupStorage, initial, logSession: logger.sessionId, restart: restartForStorage,
      quit: requestQuit, operations, quitting, reportFailure: error => recordFailure(preferencesFailure, error),
    })
    windowLifecycle = view.lifecycle
    const ports = windowPorts(view, {
      session: startupStorage, operations, quitting, fail, report: recordFailure,
      subscribe: (contents, page) => bridge.bindLogViewer(contents, { page, writer: logger }),
    })
    browserStorage = bridge.connectMainWindow(ports, {
      session: startupStorage, logger, downloads, operations, runtimeDeclarations: windowDeclarations(snapshot),
      report: recordFailure, reportTransportFault, quit: requestQuit, quitting, restart: restartForStorage,
    })
    await view.load()
    void operations('electron')('INFO', 'window_loaded', '桌面窗口已载入')
  }

  async function drainDownloads() {
    // 页面卸载后排空本轮下载请求，再交还原生会话。
    try {
      return await downloads?.shutdown() !== false
    } catch (error) {
      await recordFailure(downloadShutdownFailure, error)
      return false
    }
  }

  async function drainLogs() {
    try {
      await fatalReport
      const readyLog = logger ?? await opening
      await readyLog?.close()
      return true
    } catch {
      reportTransportFault()
      return false
    }
  }

  async function shutdown() {
    if (shuttingDown) return
    shuttingDown = true
    // 提前退出时取消握手，已打开的通道等候队列和宿主的 EOF。
    if (!logger && !fatalReport) startup.abort()
    const downloadsClosed = await drainDownloads()
    const logsClosed = await drainLogs()
    const clean = browserClosed === true && downloadsClosed && logsClosed && exitCode === 0
    try { if (clean) control.closed(startupStorage.sessionId) } catch {
      console.error(localLogLine('ERROR', 'electron', '元数据关闭校验未完成'))
    }
    // 启动失败同样等待日志关闭，状态码由外层 Rust 监督进程读取。
    app.exit(exitCode)
  }

  function fail(context: Failure, error: unknown) {
    if (fatalReport || shuttingDown) return
    exitCode = 1
    // 窗口装载之前也可能出错。先登记报告，再请求退出，避免 will-quit 抢先关闭通道。
    fatalReport = loggingChannel().then(channel => {
      logger = channel
      return recordFailure(context, error)
    }).catch(reportTransportFault)
    requestQuit()
  }

  async function prepareWindow() {
    logger = await loggingChannel()
    if (quitRequested) return
    // 先确定活动目录并取得日志租约，再接入原生下载通道。
    downloads = bridge.connectDownloads(startupStorage)
    await app.whenReady()
    if (quitRequested) return
    // 在转储询问和首个窗口之前恢复语言与关窗策略。
    const initial = await accessPreferences(app.getAppPath(), []).catch(async error => {
      await recordFailure(preferencesFailure, error)
      return undefined
    })
    if (quitRequested) return
    // 转储须在渲染器创建前配置，无法开启转储不影响正常窗口启动。
    await configureMinidumps({ app, dialog, crashReporter, sessionId: logger.sessionId, language: initial?.language },
      () => prepareMinidump(app.getAppPath())).catch(() => operations('crash')('WARN', 'minidump_unavailable', '本地内存转储未启用'))
    return initial
  }

  async function launch() {
    try {
      await openWindow(await prepareWindow())
    } catch (error) {
      // 正常退出中 loadURL 也可能因窗口已销毁而拒绝。
      if (!quitRequested) fail(loadFailure, error)
    }
  }

  function start() {
    let earlyFailure = 'ELECTRON_DESKTOP_HANDOFF 交接原生桌面启动器失败'
    try {
      if (!bridge.hasDesktopSupervisor()) return bridge.execDesktop(app.getAppPath())
      earlyFailure = 'ELECTRON_DESKTOP_BOOTSTRAP 初始化桌面运行环境失败'
      // 宿主请求与普通关窗走同一封存路径，在日志或页面就绪前也可以接收。
      control = bridge.watchWindowShutdown(requestQuit)
      configureProfile()
    } catch {
      // 此时可能没有宿主，不能把路径、握手回执或异常正文直接写到 stderr。
      console.error(localLogLine('ERROR', 'electron', earlyFailure))
      app.exit(1)
      return
    }

    // 在 Chromium 就绪前声明视频流支持，具体文件读取在窗口创建后授权。
    protocol.registerSchemesAsPrivileged([{ scheme: gameMediaScheme, privileges: { standard: true, stream: true } }])
    app.on('before-quit', event => {
      if (windowLifecycle?.beforeQuit(event)) return
      quitRequested = true
      if (!browserStorage || browserClosed !== undefined) return
      event.preventDefault()
      const storage = browserStorage
      closingBrowser ??= Promise.resolve().then(() => storage.close()).then(
        closed => { browserClosed = closed === true },
        () => { browserClosed = false },
      ).then(() => app.quit())
    })
    // Chromium 的辅助进程不等于渲染器。只将明确的 crash 或 OOM 通知写成崩溃证据。
    app.on('child-process-gone', (_event, details) => {
      if (!logger || shuttingDown || details.reason === 'clean-exit') return
      const crash = ['crashed', 'oom'].includes(details.reason)
      void logger.electron({
        level: crash ? 'ERROR' : 'WARN', module: 'electron', target: crash ? 'electron.crash' : 'electron.lifecycle',
        event: crash ? 'child_crash' : 'child_exit', message: 'Chromium 子进程退出',
        fields: { component: details.type, reason: details.reason, exitCode: details.exitCode },
      }).catch(reportTransportFault)
    })
    app.on('window-all-closed', requestQuit)
    app.on('will-quit', event => {
      // will-quit 在页面卸载后触发，因此此时不会再产生新的渲染器日志。
      event.preventDefault()
      void shutdown()
    })
    // 终端信号可能在窗口创建前到来，沿用同一条有时限的关闭路径。
    for (const signal of ['SIGHUP', 'SIGINT', 'SIGTERM']) {
      process.on(signal, requestQuit)
    }
    // 主进程异常时同样返回失败，防止 Electron 的默认异常对话框阻塞无人值守的退出。
    for (const name of ['uncaughtException', 'unhandledRejection']) {
      process.on(name, (error: unknown) => fail({
        event: 'main_exception', target: 'electron.crash', level: 'FATAL', code: 'ELECTRON_MAIN_EXCEPTION', message: '桌面主进程发生未处理异常',
      }, error))
    }
    void launch()
  }

  start()
}
