import { app, BrowserWindow, dialog, Menu, nativeTheme, shell } from 'electron'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { translate } from '../locales/translate.mjs'
import { bindDesktopDiagnostics } from './main-diagnostics.mjs'
import { bindDesktopLibrary } from './main-library.mjs'
import { accessPreferences, bindPreferences } from './desktop/preferences.mjs'
import { ranges } from './desktop/appearance.mjs'
import { bindWindowLifecycle, loadWindowIcon } from './desktop/window-lifecycle.mjs'
import { bindAutostart } from './desktop/autostart.mjs'
import { bindStorage } from './desktop/storage.mjs'
import { bindMetadata } from './desktop/metadata.mjs'
import { bindOnboarding } from './desktop/onboarding.mjs'
import { bindBrowserStorage } from './desktop/browser-storage.mjs'
import { bindDownloadConfig } from './downloads/download-config.mjs'
import { bindVersionCheck } from './desktop/version-check.mjs'
import { bindSystemInfo } from './desktop/system-info.mjs'
import { sameDocument } from './shared/ipc.mjs'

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
  // 恢复优先于迁移提示，受限窗口不能调用存储迁移操作。
  if (session.mode === 'recovery') page.hash = '/settings?section=data-recovery'
  else if (session.needsAttention) {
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
  // 日志会话只交给普通预加载；受限页没有常规 IPC 和日志依赖。
  const additionalArguments = session.mode === 'recovery' ? ['--ssmt4-metadata-recovery'] : [`--ssmt4-log-session=${logger.sessionId}`]
  if (develop && session.mode === 'normal') additionalArguments.push('--ssmt4-desktop-dev')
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

function bindRecoveryWindow({ contents, page }, { quitting, fail, loadFailure }) {
  // 只允许在受限文档内切换路由；不能借重定向加载其他页面。
  for (const name of ['will-navigate', 'will-redirect']) {
    contents.on(name, event => {
      if (event.isMainFrame && !sameDocument(event.url, page)) event.preventDefault()
    })
  }
  // 渲染器故障不会通过常规诊断绑定处理，但仍须让监督者收到非零退出。
  contents.once('render-process-gone', (_event, { reason }) => {
    if (reason !== 'clean-exit' && !quitting()) fail(loadFailure, new Error(reason))
  })
}

function bindNormalWindow(view, { root, session, logger, downloads, restart, operations, ...diagnostics }) {
  const { window, page, icon, contents, confirmRestart } = view
  // 运行中的浏览器档案绑定到本轮原生会话；首次观测失败才转入监督者的恢复轮次。
  const browserStorage = bindBrowserStorage(contents, page, {
    root, sessionId: session.sessionId, onRecovery: restart,
  })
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

export function createMainWindow({ session, initial, logger, downloads, restart, quit, operations, preferencesFailure, loadFailure, ...diagnostics }) {
  const root = app.getAppPath()
  const page = landingPage({ root, session, operations })
  const icon = loadWindowIcon()
  const develop = page.protocol === 'http:'
  const window = browserWindow({ root, icon, session, logger, initial, develop })
  const contents = window.webContents
  // 恢复窗口仍用同一个原生关窗策略，但不会从损坏的配置载入退出偏好。
  const lifecycle = bindWindowLifecycle(window, page, {
    icon, quit, isQuitting: diagnostics.quitting, reportFailure: error => diagnostics.report(preferencesFailure, error),
  })
  const confirmRestart = () => lifecycle.confirmQuit(restart)
  const view = { window, page, icon, contents, lifecycle, initial, confirmRestart }
  let browserStorage
  // 两种模式共同拥有窄恢复 IPC；只有普通窗口能请求 Chrome 档案的现场观测。
  bindMetadata(contents, page, {
    root, session, restart: confirmRestart, checkBrowser: () => browserStorage?.check(),
  })
  if (session.mode === 'normal') {
    if (develop) bindOnboarding(contents, page, root)
    browserStorage = bindNormalWindow(view, { root, session, logger, downloads, restart, operations, ...diagnostics })
    // 此监听在关窗策略之后：隐藏到托盘或取消退出时，不要求页面封存。
    window.on('close', event => {
      if (event.defaultPrevented || diagnostics.quitting()) return
      event.preventDefault()
      quit()
    })
  } else {
    bindRecoveryWindow(view, { ...diagnostics, loadFailure })
  }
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
    root,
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
