import { app, BrowserWindow, crashReporter, dialog, shell } from 'electron'
import { join } from 'node:path'
import { messagesFor, translate } from '../locales/translate.mjs'
import { openLogChannel } from './shared/channel.mjs'
import { resilientLog } from './shared/resilient-log.mjs'
import { bindLogStoragePolicy, bindOpenLogViewer } from './desktop/diagnostic-settings.mjs'
import { bindLogViewer } from './desktop/live-log.mjs'
import { bindWindowDiagnostics } from './desktop/window-logging.mjs'
import { localMinidumps } from './desktop/minidump.mjs'

// 首次握手借用宿主连接；之后的每次重连由传输层启动私有写者。
export function openDesktopLog(signal, reportFault) {
  return resilientLog((reconnect, onDisconnect) => openLogChannel(app.getAppPath(), {
    signal, reconnect, onDisconnect,
  }), reportFault)
}

// 转储须在渲染器创建前配置；无法开启转储不影响正常窗口启动。
export function enableLocalDumps(sessionId, log, language) {
  return localMinidumps({ app, crashReporter, dialog, sessionId, language }).catch(() =>
    log('WARN', 'minidump_unavailable', '本地内存转储未启用'))
}

const viewerPage = new URL('./desktop/log-viewer.html', import.meta.url)

function createLogViewer({ writer, language, icon, report, devTools }) {
  const root = app.getAppPath()
  const window = new BrowserWindow({
    title: translate(language, 'logViewer.title'),
    width: 920, height: 560, minWidth: 440, minHeight: 300, show: false, icon,
    webPreferences: {
      sandbox: true, contextIsolation: true, nodeIntegration: false, devTools,
      preload: join(root, 'electron/desktop/log-viewer-preload.cjs'),
      // 静态文案随窗口启动传入；不让 file: 页面跨源读文件或增加 IPC 权限。
      additionalArguments: [
        `--ssmt4-log-language=${language}`,
        `--ssmt4-log-messages=${encodeURIComponent(JSON.stringify(messagesFor(language, 'logViewer.')))}`,
      ],
    },
  })
  // 创建窗口即获取统一日志的实时起点，不等页面加载或首个 IPC。
  const dispose = bindLogViewer(window.webContents, { page: viewerPage, writer })
  window.once('closed', dispose)
  window.setMenu(null)
  // 日志窗口不会访问应用路由，也不允许页面打开其他窗口或跟随跳转。
  const contents = window.webContents
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  for (const name of ['will-navigate', 'will-redirect']) contents.on(name, event => event.preventDefault())
  // 只销毁崩溃的查看器；应用主窗口和写者继续运行。
  contents.once('render-process-gone', (_event, { reason, exitCode }) => {
    if (reason !== 'clean-exit' && !window.isDestroyed()) {
      void report({ event: 'log_viewer_gone', code: 'LOG_VIEWER_RENDER_GONE', message: '日志查看器进程异常退出' },
        new Error('reason=' + reason + ', exitCode=' + exitCode))
      window.destroy()
    }
  })
  return window
}

function viewerOpener(owner, { logger, language, icon, report, devTools }) {
  let viewer, loading
  // 主窗口真正关闭时不让临时查看器继续占用应用生命周期。
  owner.once('closed', () => viewer?.destroy())
  return async () => {
    if (!viewer) {
      const window = createLogViewer({ writer: logger, language: language(), icon, report, devTools })
      viewer = window
      // 加载期间的连续点击共用同一个窗口，不重复建立边界。
      window.once('closed', () => { viewer = loading = undefined })
      loading = window.loadURL(viewerPage.href).catch(error => {
        // 用户关窗可中断 loadURL；只把仍在使用的窗口加载失败记为故障。
        if (window.isDestroyed()) return
        window.destroy()
        throw error
      })
    }
    const window = viewer
    await loading
    if (window.isDestroyed()) return false
    if (window.isMinimized()) window.restore()
    window.show()
    window.focus()
  }
}

export function bindDesktopDiagnostics(window, page, { language, icon, ...handlers }) {
  // 主页面从未取得日志读取处理器。
  bindWindowDiagnostics(window.webContents, page, { ...handlers, open: url => shell.openExternal(url) })
  // 查看器自身始终加载 file: 页面；调试权限由创建它的桌面会话决定。
  bindOpenLogViewer(window.webContents, page, viewerOpener(window, { ...handlers, language, icon, devTools: page.protocol === 'http:' }))
  bindLogStoragePolicy(window.webContents, page, handlers.logger)
}
