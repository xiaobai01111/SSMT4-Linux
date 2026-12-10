import { app, BrowserWindow, dialog, Menu, nativeTheme, shell } from 'electron'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { translate } from '../../locales/translate.mjs'
import { bindDesktopDiagnostics } from './diagnostics/bindings.mjs'
import { bindDesktopLibrary } from '../library/bindings.mjs'
import { accessPreferences, bindPreferences } from './preferences.mjs'
import { ranges } from './appearance.mjs'
import { bindWindowLifecycle, loadWindowIcon } from './window-lifecycle.mjs'
import { bindAutostart } from './autostart.mjs'
import { bindStorage } from './storage.mjs'
import { bindMetadata } from './metadata.mjs'
import { bindDiagnosticReport } from './diagnostic-report.mjs'
import { bindPortableSettings } from './portable-settings.mjs'
import { bindOnboarding } from './onboarding.mjs'
import { bindBrowserStorage } from './browser-storage.mjs'
import { readBrowserSource } from './browser-source.mjs'
import { bindDownloadConfig } from '../downloads/download-config.mjs'
import { bindVersionCheck } from './version-check.mjs'
import { bindSystemInfo } from './system-info.mjs'

function pageURL(root) {
  // 开发端口来自 Rust 的就绪探测。静态产物保留原 file origin，以复用 Chromium 里的用户数据。
  const value = process.env.SSMT4_DESKTOP_PORT
  if (value === undefined || process.env.SSMT4_INSTALLED_LAUNCHER) return pathToFileURL(join(root, '.output/public/index.html'))
  const port = Number(value)
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('桌面开发端口无效')
  return new URL(`http://127.0.0.1:${port}/`)
}

function landingPage({ root, session, operations }) {
  const page = pageURL(root)
  if (session.needsAttention && !session.reportAttention && !session.reason && !session.profileIssue) {
    void operations('storage')('WARNING', 'layout_attention', '目录迁移尚未完成，引导用户核对存储设置')
    page.hash = '/settings?section=general'
  }
  return page
}

function bindBrowserShortcuts(window, devTools, language = 'zh-CN') {
  const label = translate(language, 'desktop.window.browserShortcuts')
  // Electron 的 viewMenu 自带重载和开发者工具；静态页只注册缩放和全屏。
  const template = devTools ? [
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

function browserWindow({ root, icon, session, logger, initial, develop }) {
  // 档案隔离只移除原档案观测桥，窗口仍提供同样的业务导航。
  const additionalArguments = [`--ssmt4-log-session=${logger.sessionId}`]
  if (session.mode === 'recovery') additionalArguments.push('--ssmt4-metadata-recovery')
  if (session.observeBrowser) additionalArguments.push('--ssmt4-observe-browser')
  if (!session.databaseReady) additionalArguments.push('--ssmt4-database-unavailable')
  // 只传故障标记；实际原因由维护页经原生报告读取。
  if (session.reportAttention || session.reason || session.profileIssue) additionalArguments.push('--ssmt4-startup-issue')
  if (develop && session.databaseReady) additionalArguments.push('--ssmt4-desktop-dev')
  if (session.resourceMissing) additionalArguments.push('--ssmt4-resource-missing')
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

function bindWindow(view, { root, session, logger, downloads, restart, operations, ...diagnostics }) {
  const { window, page, icon, contents, confirmRestart } = view
  // 只把真实原档案交给观测桥；报告中的其他源不触发 Chromium 重启。
  const browserStorage = session.observeBrowser ? bindBrowserStorage(contents, page, {
    root, sessionId: session.sessionId, onRecovery: restart,
  }) : undefined
  const language = bindWindowPreferences(view, { root, operations })
  // 窗口权限须在页面脚本运行前注册。重定向也要核对目的文档。
  bindDesktopDiagnostics(window, page, { ...diagnostics, logger, language, icon })
  bindDesktopLibrary(window, page, { root, writer: logger, operations })
  downloads.bind(contents, page)
  bindDownloadConfig(contents, page, { root })
  bindSystemInfo(contents, page, root)
  bindAutostart(contents, page, { root })
  bindStorage(contents, page, {
    root, restart: confirmRestart,
    choose: defaultPath => dialog.showOpenDialog(window, { defaultPath, properties: ['openDirectory', 'createDirectory'] }),
  })
  bindVersionCheck(contents, page, {
    log: operations('version_check'),
    // 程序发布页只能从最近一次成功检测的回执中打开。
    root, openConfig: path => shell.openPath(path), openRelease: url => shell.openExternal(url),
  })
  return browserStorage
}

export function createMainWindow({ session, initial, logger, downloads, restart, quit, operations, preferencesFailure, ...diagnostics }) {
  const root = app.getAppPath()
  const page = landingPage({ root, session, operations })
  const icon = loadWindowIcon()
  const develop = page.protocol === 'http:'
  const window = browserWindow({ root, icon, session, logger, initial, develop })
  const contents = window.webContents
  // 使用同一关窗策略；读不到已保存的偏好时保留窗口默认值。
  const lifecycle = bindWindowLifecycle(window, page, {
    icon, quit, isQuitting: diagnostics.quitting, reportFailure: error => diagnostics.report(preferencesFailure, error),
  })
  const confirmRestart = () => lifecycle.confirmQuit(restart)
  const view = { window, page, icon, contents, lifecycle, initial, confirmRestart }
  const browserStorage = bindWindow(view, { root, session, logger, downloads, restart, operations, ...diagnostics })
  // 临时档案没有观测句柄，也不能把空的页面值交给恢复命令。
  bindMetadata(contents, page, {
    root, session, restart: confirmRestart, checkBrowser: sample => browserStorage?.check(sample),
    readBrowserSource: source => !diagnostics.quitting() && readBrowserSource({
      owner: contents, source, createWindow: options => new BrowserWindow(options),
    }),
  })
  bindDiagnosticReport(window, page, { root, dialog })
  bindPortableSettings(window, page, { root, dialog })
  // 缺库时没有可完成的开发引导，不能让它挡住应用与异常处理。
  if (develop && session.databaseReady) bindOnboarding(contents, page, { root, quit })
  // 此监听在关窗策略之后：隐藏到托盘或取消退出时，不要求页面封存。
  window.on('close', event => {
    if (event.defaultPrevented || diagnostics.quitting()) return
    event.preventDefault()
    // 等原关窗的取消交回 Electron，避免它撤销同步发起的退出。
    setImmediate(quit)
  })
  // 交回主进程后才 loadURL，确保页面首次观测前，退出路径已取得本窗口的封存句柄。
  return { window, page, lifecycle, browserStorage }
}

function bindWindowPreferences({ window, page, lifecycle, initial }, { root, operations }) {
  let savedHeight = ranges.titlebarHeight.default
  let previewHeight = null, language = 'zh-CN'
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
  function apply(values) {
    // 偏好写入可能晚于关窗完成，不再更新已销毁的原生窗口。
    if (window.isDestroyed()) return
    savedHeight = values.appearance.titlebarHeight
    language = values.language
    nativeTheme.themeSource = values.theme
    updateColors()
    lifecycle.apply(values)
  }
  if (initial) apply(initial)
  bindPreferences(window.webContents, page, {
    root, initial,
    access: async (args, id) => {
      const values = await accessPreferences(root, args, id)
      apply(values)
      // 只记录持久化写入；实时预览和设置的具体取值不进入日志。
      if (args.length) void operations('preferences')('INFO', 'saved', `已保存设置：${args[0]}`)
      return values
    },
    previewTitlebarHeight: height => {
      previewHeight = height
      updateOverlay()
    },
  })
  return () => language
}
