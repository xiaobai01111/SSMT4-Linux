import type { BrowserWindow, NativeImage } from 'electron'
import type { Language, Preferences } from '../desktop/preferences.ts'
import { app, dialog, Menu, nativeImage, Tray } from 'electron'
import { join } from 'node:path'
import { translate } from '../shared/translate.ts'

// 开发和静态模式都从应用根目录取图，桌面会话只接收缩小后的位图。
export function loadWindowIcon() {
  return nativeImage.createFromPath(join(app.getAppPath(), 'public/icon.png')).resize({ width: 256 })
}

// 生命周期只需询问当前退出意图，并在确认后调用入口提供的关闭动作。
interface LifecycleOptions {
  icon: NativeImage
  quit(): void
  isQuitting(): boolean
  reportFailure(error: unknown): Promise<void>
}

export function bindWindowLifecycle(window: BrowserWindow, { icon, quit, isQuitting, reportFailure }: LifecycleOptions) {
  // 保持 Tray 的强引用，隐藏窗口期间仍需接收桌面激活事件。
  let tray: Tray | undefined
  let language: Language = 'zh-CN'
  let confirmExit = false
  let prompting = false
  let initiallyShown = false
  let showTimer: ReturnType<typeof setTimeout> | undefined
  const t = (key: string) => translate(language, key)

  function show() {
    // 托盘和桌面激活只负责恢复主窗口，不抢在首次显示之前。
    if (!initiallyShown || isQuitting()) return
    // X11 的最小化和隐藏是独立状态，先还原再激活窗口。
    if (window.isMinimized()) window.restore()
    window.show()
    window.focus()
  }

  function showInitially() {
    if (initiallyShown) return
    initiallyShown = true
    clearTimeout(showTimer)
    show()
  }
  window.once('ready-to-show', showInitially)
  window.webContents.once('did-finish-load', () => {
    // 部分 Wayland 桌面要先显示窗口才给首帧；只在页面已载入后开始等。
    if (!initiallyShown) showTimer = setTimeout(showInitially, 1000)
  })

  async function confirmQuit(action: () => void) {
    // 连续点关闭、菜单或快捷键只允许一份待答复的询问。
    if (isQuitting() || prompting) return
    if (!confirmExit) return action()
    prompting = true
    let confirmed = false
    try {
      // 托盘菜单也使用主窗口作为父窗口，取消后仍能继续操作。
      show()
      const result = await dialog.showMessageBox(window, {
        type: 'question', title: 'SSMT4-Linux', message: t('desktop.quit.question'),
        buttons: [t('desktop.quit.cancel'), t('desktop.quit.action')],
        cancelId: 0, defaultId: 0, noLink: true,
      })
      confirmed = result.response === 1
    } finally {
      prompting = false
    }
    // 在询问期间宿主可能已发来退出信号，此时不能另外登记重启。
    if (confirmed && !isQuitting()) return action()
  }

  const userQuit = () => confirmQuit(quit).catch(reportFailure)

  function setTray(enabled: boolean, locale: Language) {
    const changed = language !== locale
    language = locale
    if (!enabled) {
      tray?.destroy()
      tray = undefined
      return
    }
    if (tray && !changed) return
    if (!tray) {
      // 托盘与窗口共用图案，但不需要传输窗口用的大图。
      tray = new Tray(icon.resize({ width: 48 }))
      tray.on('click', show)
      tray.setToolTip('SSMT4-Linux')
    }
    // Linux 托盘需要重新设置完整菜单，已有菜单项的文本不会自动刷新。
    tray.setContextMenu(Menu.buildFromTemplate([
      { label: t('desktop.tray.showWindow'), click: show },
      { type: 'separator' },
      { label: t('desktop.quit.action'), click: () => userQuit() },
    ]))
  }

  // 普通关窗优先隐藏到托盘。明确的「退出」则直接进入确认流程。
  window.on('close', event => {
    if (isQuitting()) return
    if (tray) {
      event.preventDefault()
      window.hide()
    } else if (confirmExit) {
      event.preventDefault()
      void userQuit()
    }
  })
  // 宿主信号、致命错误和已确认退出都须进入原有的日志排空流程。
  function beforeQuit(event: Pick<Event, 'preventDefault'>) {
    if (isQuitting() || !confirmExit) return false
    event.preventDefault()
    void userQuit()
    return true
  }
  app.on('activate', show)
  window.once('closed', () => {
    clearTimeout(showTimer)
    app.off('activate', show)
    tray?.destroy()
  })
  return {
    beforeQuit, userQuit,
    confirmQuit,
    apply(values: Preferences) {
      confirmExit = values.confirmExit
      setTray(values.closeToTray, values.language)
    },
  }
}
