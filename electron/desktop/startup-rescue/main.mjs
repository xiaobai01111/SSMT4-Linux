import { app, BrowserWindow, dialog } from 'electron'
import { writeFileSync } from 'node:fs'
import { dirname, isAbsolute, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { messagesFor, translate } from '../../../locales/translate.mjs'
import { bindOperation } from '../../shared/business-ipc.mjs'
import { watchWindowShutdown } from '../launcher.mjs'
import { bindPortableSettings } from '../portable-settings.mjs'

async function start() {
  const [failures, build, receipt, token] = JSON.parse(process.env.SSMT4_STARTUP_RESCUE)
  // 交接令牌只留在主进程，避免后续派生进程继承一次性凭据。
  delete process.env.SSMT4_STARTUP_RESCUE
  const profile = app.commandLine.getSwitchValue('user-data-dir')
  // 回执和 Chromium 档案必须位于宿主为本轮创建的同一个私有目录。
  if (!isAbsolute(profile) || join(dirname(profile), 'profile') !== profile || join(dirname(profile), 'retry') !== receipt
      || !/^[0-9a-f-]{36}$/.test(token) || typeof build !== 'string'
      || (failures !== null && (!Number.isSafeInteger(failures) || failures <= 0))) throw new Error('STARTUP_RESCUE_HANDOFF')
  let quitting = false
  const quit = () => {
    quitting = true
    app.quit()
  }
  watchWindowShutdown(quit)
  // Chromium 会话和崩溃文件都留在隔离档案，不访问原用户档案。
  app.setPath('userData', profile)
  app.setPath('sessionData', profile)
  app.setPath('crashDumps', profile)
  app.commandLine.appendSwitch('disable-background-networking')
  app.on('window-all-closed', quit)
  await app.whenReady()
  if (quitting) return

  const prefix = 'desktop.startupRescue.'
  const language = app.getLocale().startsWith('zh') ? 'zh-CN' : 'en'
  const labels = { ...messagesFor(language, prefix), ...messagesFor(language, 'dataRecovery.portable.') }
  labels[`${prefix}reason`] = translate(language, `${prefix}${failures === null ? 'unavailable' : 'failed'}`, { count: failures ?? 0 })
  // 摘要只取本次启动的公开信息；不访问真实数据或此前的日志、转储和偏好。
  const diagnostic = { mode: 'read-only', build, platform: process.platform, architecture: process.arch,
    status: failures === null ? 'startup-record-unavailable' : 'repeated-startup-failure', consecutiveFailures: failures }
  const argument = encodeURIComponent(JSON.stringify({ language, labels, diagnostic }))
  const page = new URL('./index.html', import.meta.url)
  const window = new BrowserWindow({
    title: labels[`${prefix}title`], width: 650, height: 555, minWidth: 425, minHeight: 385, show: false,
    webPreferences: {
      sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false, partition: 'startup-rescue',
      preload: fileURLToPath(new URL('./preload.cjs', import.meta.url)), additionalArguments: [`--ssmt4-rescue-view=${argument}`],
    },
  })
  window.setMenu(null)
  const contents = window.webContents
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  for (const name of ['will-navigate', 'will-redirect']) contents.on(name, event => event.preventDefault())
  contents.once('render-process-gone', (_event, { reason }) => { if (!quitting && reason !== 'clean-exit') app.exit(1) })
  bindPortableSettings(window, page, { root: fileURLToPath(new URL('../../../', import.meta.url)), dialog, readOnly: true })
  bindOperation(contents, { page, channel: 'ssmt4:startup-rescue:retry', denied: false }, (event, ...args) => {
    // 一般页面允许哈希路由，救援重试仍只认交接时指定的完整文档地址。
    if (quitting || args.length || event.senderFrame.url !== page.href) return false
    return {
      module: 'desktop', event: 'startup-rescue-retry',
      // 救援不记录业务结果，预加载脚本只识别布尔回执。
      skip: () => true,
      onFailure: () => false,
      run: () => {
        // 只写本轮私有的一次性回执，不重置启动记录，也不接受来自页面的路径。
        try { writeFileSync(receipt, token, { flag: 'wx', mode: 0o600 }) } catch { return false }
        quit()
        return true
      },
    }
  })
  window.once('ready-to-show', () => { if (!quitting) window.show() })
  await window.loadURL(page.href).catch(error => { if (!quitting) throw error })
}

start().catch(() => {
  console.error('STARTUP_RESCUE_WINDOW_FAILED')
  app.exit(1)
})
