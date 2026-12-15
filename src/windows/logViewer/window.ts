import type { NativeImage } from 'electron'
import type { Language } from '../../desktop/preferences.ts'
import type { Report, Subscribe } from '../contracts.ts'
import { app, BrowserWindow } from 'electron'
import { join } from 'node:path'
import { messagesFor, translate } from '../../shared/translate.ts'

const viewerPage = new URL('./index.html', import.meta.url)

// 打开时读取当前语言。已创建的静态文档在其生命周期内使用同一份文案。
interface ViewerOptions {
  subscribe: Subscribe
  language: Language
  icon: NativeImage
  report: Report
  devTools: boolean
}

type OpenerOptions = Omit<ViewerOptions, 'language'> & { language(): Language }

function createLogViewer({ subscribe, language, icon, report, devTools }: ViewerOptions) {
  const root = app.getAppPath()
  const window = new BrowserWindow({
    title: translate(language, 'logViewer.title'),
    width: 920, height: 560, minWidth: 440, minHeight: 300, show: false, icon,
    webPreferences: {
      sandbox: true, contextIsolation: true, nodeIntegration: false, devTools,
      preload: join(root, 'electron/entry/log-viewer.cjs'),
      // 静态文案随窗口启动传入；不让 file: 页面跨源读文件或增加 IPC 权限。
      additionalArguments: [
        `--ssmt4-log-language=${language}`,
        `--ssmt4-log-messages=${encodeURIComponent(JSON.stringify(messagesFor(language, 'logViewer.')))}`,
      ],
    },
  })
  // 创建窗口即获取统一日志的实时起点，不等页面加载或首个 IPC。
  const dispose = subscribe(window.webContents, viewerPage)
  window.once('closed', dispose)
  window.setMenu(null)
  // 日志窗口不会访问应用路由，也不允许页面打开其他窗口或跟随跳转。
  const contents = window.webContents
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  contents.on('will-navigate', event => event.preventDefault())
  contents.on('will-redirect', event => event.preventDefault())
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

export function viewerOpener(owner: BrowserWindow, { subscribe, language, icon, report, devTools }: OpenerOptions) {
  let viewer: BrowserWindow | undefined
  let loading: Promise<void> | undefined
  // 主窗口真正关闭时不让临时查看器继续占用应用生命周期。
  owner.once('closed', () => viewer?.destroy())
  return async () => {
    if (!viewer) {
      const window = createLogViewer({ subscribe, language: language(), icon, report, devTools })
      viewer = window
      // 加载期间的连续点击共用同一个窗口，不重复建立边界。
      window.once('closed', () => {
        viewer = undefined
        loading = undefined
      })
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
