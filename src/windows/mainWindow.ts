import type { BrowserWindowConstructorOptions, MenuItemConstructorOptions, NativeImage } from 'electron'
import type { Language, Preferences } from '../desktop/preferences.ts'
import type { Operations, WindowSession } from './contracts.ts'
import { app, BrowserWindow, dialog, Menu, nativeTheme, screen } from 'electron'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { translate } from '../shared/translate.ts'
import { windowPickers } from './pickers.ts'
import { primaryDisplaySize } from './display.ts'
import { ranges } from '../shared/appearance.ts'
import { bindWindowLifecycle, loadWindowIcon } from './windowLifecycle.ts'

// 原生偏好可能读取失败；无初始值时保留窗口和托盘的默认外观。
interface MainOptions {
  session: WindowSession
  initial?: Preferences
  logSession?: string
  restart(): void
  quit(): void
  quitting(): boolean
  operations: Operations
  reportFailure(error: unknown): Promise<void>
}

type WindowSettings = Pick<MainOptions, 'session' | 'initial' | 'logSession'> & {
  root: string
  icon: NativeImage
  develop: boolean
}

function pageURL(root: string) {
  // 开发端口来自 Rust 的就绪探测。静态产物保留原 file origin，以复用 Chromium 里的用户数据。
  const value = process.env.SSMT4_DESKTOP_PORT
  if (value === undefined || process.env.SSMT4_INSTALLED_LAUNCHER) return pathToFileURL(join(root, '.output/public/index.html'))
  const port = Number(value)
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('桌面开发端口无效')
  return new URL(`http://127.0.0.1:${port}/`)
}

function landingPage({ root, session, operations }: Pick<MainOptions, 'session' | 'operations'> & { root: string }) {
  const page = pageURL(root)
  // 仅有迁移待办时打开存储设置，启动故障仍由原有的维护页引导。
  if (session.needsAttention && !session.reportAttention && !session.reason && !session.profileIssue) {
    void operations('storage')('WARNING', 'layout_attention', '目录迁移尚未完成，引导用户核对存储设置')
    page.hash = '/settings?section=general'
  }
  return page
}

function bindBrowserShortcuts(window: BrowserWindow, devTools: boolean, language: Language = 'zh-CN') {
  const label = translate(language, 'desktop.window.browserShortcuts')
  // Electron 的 viewMenu 自带重载和开发者工具；静态页只注册缩放和全屏。
  const template: MenuItemConstructorOptions[] = devTools ? [
    { role: 'viewMenu' },
    { label, visible: false, submenu: [
      { role: 'toggleDevTools', accelerator: 'F12' },
      { role: 'reload', accelerator: 'F5' },
      { role: 'forceReload', accelerator: 'Ctrl+F5' },
      { role: 'forceReload', accelerator: 'Shift+F5' },
    ] },
  ] : [{ label, submenu: [
    { role: 'resetZoom' }, { role: 'zoomIn' }, { role: 'zoomOut' }, { role: 'togglefullscreen' },
  ] }]
  window.setMenu(Menu.buildFromTemplate(template))
  // 自绘标题栏只隐藏菜单外观，窗口仍由 Electron 分发快捷键。
  window.setMenuBarVisibility(false)
}

function browserWindow({ root, icon, session, logSession, initial, develop }: WindowSettings) {
  // 档案隔离只移除原档案观测桥，窗口仍提供同样的业务导航。
  const flags = {
    'metadata-recovery': session.mode === 'recovery',
    'observe-browser': session.observeBrowser,
    'database-unavailable': !session.databaseReady,
    // 只传故障标记；实际原因由对应维护页经原生报告读取。
    'startup-issue': session.reportAttention || session.profileIssue || (session.reason && !session.runtimeUnavailable),
    'runtime-unavailable': session.runtimeUnavailable,
    'desktop-dev': develop && session.databaseReady,
    'resource-missing': session.resourceMissing,
  }
  const active = Object.entries(flags).filter(([, enabled]) => enabled).map(([flag]) => `--ssmt4-${flag}`)
  const additionalArguments = [`--ssmt4-log-session=${logSession}`, ...active]
  const window = new BrowserWindow({
    width: 1280, height: 720, minWidth: 640, minHeight: 400,
    show: false, icon, backgroundColor: '#0e1015',
    titleBarStyle: 'hidden', titleBarOverlay: { color: '#111218', symbolColor: '#eef0f5', height: ranges.titlebarHeight.default },
    webPreferences: {
      sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: develop,
      preload: join(root, 'electron/preload.cjs'), additionalArguments,
    },
  })
  bindBrowserShortcuts(window, develop, initial?.language)
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  return window
}

export function createMainWindow({ session, initial, logSession, restart, quit, operations, quitting, reportFailure }: MainOptions) {
  const root = app.getAppPath()
  const page = landingPage({ root, session, operations })
  const icon = loadWindowIcon()
  const develop = page.protocol === 'http:'
  const window = browserWindow({ root, icon, session, logSession, initial, develop })
  const contents = window.webContents
  // 使用同一关窗策略；读不到已保存的偏好时保留窗口默认值。
  const lifecycle = bindWindowLifecycle(window, { icon, quit, isQuitting: quitting, reportFailure })
  const confirmRestart = () => lifecycle.confirmQuit(restart)
  // 此监听在关窗策略之后：隐藏到托盘或取消退出时，不要求页面封存。
  window.on('close', event => {
    if (event.defaultPrevented || quitting()) return
    event.preventDefault()
    // 等原关窗的取消交回 Electron，避免它撤销同步发起的退出。
    setImmediate(quit)
  })
  // 先向主进程交付窗口，再由它注册页面与原生助手之间的通信。
  return {
    root, window, page, icon, contents, lifecycle, develop, confirmRestart, initial, pickers: windowPickers(dialog, window),
    appearance: windowAppearance(window, lifecycle, initial),
    displaySize: () => primaryDisplaySize(screen),
    createSourceWindow: (options: BrowserWindowConstructorOptions) => new BrowserWindow(options),
    chooseDirectory: (defaultPath: string) => dialog.showOpenDialog(window, { defaultPath, properties: ['openDirectory', 'createDirectory'] }),
    load: () => window.loadURL(page.href),
  }
}

function windowAppearance(window: BrowserWindow, lifecycle: ReturnType<typeof bindWindowLifecycle>, initial?: Preferences) {
  // 即时预览独立于持久化回执。撤销预览时，恢复到最近一次保存的高度。
  let savedHeight = ranges.titlebarHeight.default
  let previewHeight: number | null = null, language: Language = 'zh-CN'
  function updateOverlay() {
    const dark = nativeTheme.shouldUseDarkColors
    window.setTitleBarOverlay({
      height: previewHeight ?? savedHeight,
      color: dark ? '#111218' : '#f1f2f6', symbolColor: dark ? '#eef0f5' : '#222531',
    })
  }
  function updateColors() {
    updateOverlay()
    window.setBackgroundColor(nativeTheme.shouldUseDarkColors ? '#0e1015' : '#f6f7fa')
  }
  // 跟随系统时由 Electron 通知颜色变化，即使当前停在首页也要更新原生窗口按钮。
  nativeTheme.on('updated', updateColors)
  window.once('closed', () => nativeTheme.off('updated', updateColors))
  function apply(values: Preferences) {
    // 偏好写入可能晚于关窗完成，不再更新已销毁的原生窗口。
    if (window.isDestroyed()) return
    savedHeight = values.appearance.titlebarHeight
    language = values.language
    nativeTheme.themeSource = values.theme
    updateColors()
    lifecycle.apply(values)
  }
  if (initial) apply(initial)
  return {
    apply, language: () => language,
    previewTitlebarHeight(height: number | null) {
      previewHeight = height
      updateOverlay()
    },
  }
}
