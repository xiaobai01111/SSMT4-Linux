import { app, BrowserWindow, session } from 'electron'
import { createReadStream } from 'node:fs'
import { isAbsolute } from 'node:path'
import { browserStorageSource } from '../../src/shared/browser-storage/records.mjs'
import { webAddress } from '../../src/shared/web-address.ts'
import runtime from '../shared/game-runtime-defaults.json' with { type: 'json' }
import { storageOrigin } from './browser-storage.mjs'

const profile = process.env.SSMT4_BROWSER_MAINTENANCE_PROFILE
const limit = 16 * 1024 * 1024
// 数据窗口销毁后应用仍须刷盘，并将回执完整写给原生父进程。
app.on('window-all-closed', () => {})

async function input() {
  let size = 0
  const chunks = []
  // Rust 从私有文件传入请求；载荷和安装路径都不经过渲染器参数。
  for await (const chunk of createReadStream(null, { fd: 0, autoClose: false })) {
    size += chunk.length
    if (size > limit) throw new Error('BROWSER_STORAGE_INPUT')
    chunks.push(chunk)
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'))
}

async function storage(page, change, storageSession) {
  const document = new URL(page)
  storageOrigin(document)
  const scheme = document.protocol.slice(0, -1)
  // 只为原 origin 提供隔离文档，不装载业务应用，也不访问开发服务器。
  storageSession.protocol.handle(scheme, request => new Response('', {
    status: request.url === document.href && request.method === 'GET' ? 200 : 403,
    headers: { 'Content-Type': 'text/html; charset=utf-8', 'Content-Security-Policy': "default-src 'none'; base-uri 'none'; form-action 'none'" },
  }))
  // 文档不需要设备权限或附加请求，唯一允许的请求是主文档本身。
  storageSession.setPermissionCheckHandler(() => false)
  storageSession.setPermissionRequestHandler((_contents, _permission, answer) => answer(false))
  storageSession.webRequest.onBeforeRequest((details, answer) => answer({ cancel: details.url !== document.href || details.resourceType !== 'mainFrame' }))
  const window = new BrowserWindow({ show: false, webPreferences: {
    sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false,
  } })
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  window.webContents.on('will-navigate', event => event.preventDefault())
  try {
    if (scheme === 'http') {
      // 开发 origin 可能注册了 Service Worker，维护轮次不得运行它的脚本。
      // 先用不联网的空白页创建渲染进程，否则首个 Network 命令可能一直等到宿主超时。
      await window.loadURL('about:blank')
      const protocol = window.webContents.debugger
      protocol.attach('1.3')
      await protocol.sendCommand('Network.enable')
      await protocol.sendCommand('Network.setBypassServiceWorker', { bypass: true })
    }
    await window.loadURL(document.href)
    // 执行的代码均来自随应用打包的适配器；只有经验证的数据记录作为参数序列化。
    return await window.webContents.executeJavaScript(`(async () => {
      if (location.href !== ${JSON.stringify(document.href)}) throw new Error('BROWSER_STORAGE_ORIGIN');
      const adapter = ${browserStorageSource(webAddress, runtime)};
      const change = ${JSON.stringify(change)};
      if (change !== null) {
        if (change.role === 'bookmarks') await adapter.restoreBookmarks(indexedDB, change);
        else adapter.restoreLocal(change, localStorage);
      }
      return adapter.snapshot({ idb: indexedDB, local: () => localStorage });
    })()`)
  } finally { window.destroy() }
}

async function run() {
  const request = input()
  const { page, change } = await request
  await app.whenReady()
  const storageSession = session.defaultSession
  const result = await storage(page, change, storageSession)
  // 将改动刷回原档案后再报告成功，不能用临时恢复窗口的空状态作基线。
  storageSession.flushStorageData()
  await new Promise((resolve, reject) => process.stdout.write(JSON.stringify(result), error => error ? reject(error) : resolve()))
  app.quit()
}

if (!profile || !isAbsolute(profile)) app.exit(1)
else {
  // Chromium 就绪前绑定真正的档案，防止默认 session 先打开另一个存储位置。
  app.setPath('userData', profile)
  app.setPath('sessionData', profile)
  void run().catch(() => app.exit(1))
}
