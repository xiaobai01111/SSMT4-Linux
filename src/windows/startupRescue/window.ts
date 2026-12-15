import type { WebContents } from 'electron'
import type { WindowControl } from '../contracts.ts'
import { app, BrowserWindow, dialog, session } from 'electron'
import { windowPickers } from '../pickers.ts'
import { fileURLToPath } from 'node:url'
import { messagesFor, translate } from '../../shared/translate.ts'

const partition = 'startup-rescue'

export function failRescueWindow() {
  console.error('STARTUP_RESCUE_WINDOW_FAILED')
  app.exit(1)
}

// token 仅能交给退出控制句柄。窗口获得的重试函数不暴露该字段。
interface Summary {
  failures: number | null
  build: string
}

interface Actions {
  retry(): void
  isQuitting(): boolean
}

type ChooseSettings = ReturnType<typeof windowPickers>['settings']
type Bind = (contents: WebContents, page: URL, actions: Actions & { chooseSettings: ChooseSettings }) => void

interface RescueBridge {
  handshake(profile: string): Summary & { token: string }
  watchWindowShutdown(quit: () => void): WindowControl
  preload: string
  bind: Bind
}

export async function startRescue({ handshake, watchWindowShutdown, preload, bind }: RescueBridge) {
  const profile = app.commandLine.getSwitchValue('user-data-dir')
  const { failures, build, token } = handshake(profile)
  let quitting = false
  const quit = () => {
    quitting = true
    app.quit()
  }
  const control = watchWindowShutdown(quit)
  // Chromium 会话和崩溃文件都留在隔离档案，不访问原用户档案。
  app.setPath('userData', profile)
  app.setPath('sessionData', profile)
  app.setPath('crashDumps', profile)
  app.commandLine.appendSwitch('disable-background-networking')
  app.on('window-all-closed', quit)
  await app.whenReady()
  // 宿主可以在窗口就绪之前决定关闭，不再为这一轮注册端口。
  if (quitting) return
  // 预加载脚本只属于临时分区的隔离世界。一次性标识留在主进程。
  session.fromPartition(partition).registerPreloadScript({ type: 'frame', filePath: preload })
  const retry = () => {
    control.retry(token)
    quit()
  }
  await showRescueWindow({ failures, build, bind, retry, isQuitting: () => quitting })
}

// 救援窗口与常规界面互相隔离，只使用本次启动交付的公开摘要。
async function showRescueWindow({ failures, build, isQuitting, bind, retry }: Summary & Actions & { bind: Bind }) {
  const prefix = 'desktop.startupRescue.'
  const language = app.getLocale().startsWith('zh') ? 'zh-CN' : 'en'
  const labels = { ...messagesFor(language, prefix), ...messagesFor(language, 'dataRecovery.portable.') }
  labels[`${prefix}reason`] = translate(language, `${prefix}${failures === null ? 'unavailable' : 'failed'}`, { count: failures ?? 0 })
  // 摘要只取本次启动的公开信息；不访问真实数据或此前的日志、转储和偏好。
  const diagnostic = { mode: 'read-only', build, platform: process.platform, architecture: process.arch,
    status: failures === null ? 'startup-record-unavailable' : 'repeated-startup-failure', consecutiveFailures: failures }
  const argument = encodeURIComponent(JSON.stringify({ language, labels, diagnostic }))
  // 此页只加载随包附带的静态文档，不访问正在恢复的用户目录。
  const page = new URL('./index.html', import.meta.url)
  const window = new BrowserWindow({
    title: labels[`${prefix}title`], width: 650, height: 555, minWidth: 425, minHeight: 385, show: false,
    webPreferences: {
      sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false, partition,
      preload: fileURLToPath(new URL('../../../.nuxt/windows/render.cjs', import.meta.url)), additionalArguments: [`--ssmt4-rescue-view=${argument}`],
    },
  })
  window.setMenu(null)
  const contents = window.webContents
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  contents.on('will-navigate', event => event.preventDefault())
  contents.on('will-redirect', event => event.preventDefault())
  contents.once('render-process-gone', (_event, { reason }) => { if (!isQuitting() && reason !== 'clean-exit') app.exit(1) })
  // 装载页面之前先将重试和只读核验权限绑定到这个窗口。
  bind(contents, page, { retry, isQuitting, chooseSettings: windowPickers(dialog, window).settings })
  window.once('ready-to-show', () => { if (!isQuitting()) window.show() })
  await window.loadURL(page.href).catch(error => { if (!isQuitting()) throw error })
}
