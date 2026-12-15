import type { Session } from 'electron'
import type { Restoration } from '../shared/browserStorage/protocol.ts'
import { app, BrowserWindow, session } from 'electron'
import { desktopStorageSource, storageOrigin } from '../shared/browserStorage/desktop.ts'

// 隐藏窗口关闭早于回执刷出，整轮交接完成之后再结束独立维护进程。
export function startMaintenance(transfer: () => Promise<void>) {
  void transfer().then(() => app.quit(), () => app.exit(1))
}

// 恢复记录只经 JSON 进入隔离适配器，记录字段由共用存储协议检查。
type Change = Restoration<unknown> & { role: string }
interface Maintenance {
  page: string
  change: Change | null
}

async function storage(page: string, change: Change | null, storageSession: Session): Promise<unknown> {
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
      const adapter = ${desktopStorageSource()};
      const change = ${JSON.stringify(change)};
      if (change !== null) {
        if (change.role === 'bookmarks') await adapter.restoreBookmarks(indexedDB, change);
        else adapter.restoreLocal(change, localStorage);
      }
      return adapter.snapshot({ idb: indexedDB, local: () => localStorage });
    })()`)
  } finally { window.destroy() }
}

export async function maintainBrowser(profile: string, request: Promise<Maintenance>) {
  // 数据窗口销毁后仍须刷盘，并由通信入口交付完整回执。
  app.on('window-all-closed', () => {})
  // Chromium 就绪前绑定真正的档案，防止默认 session 先打开另一个存储位置。
  app.setPath('userData', profile)
  app.setPath('sessionData', profile)
  const { page, change } = await request
  await app.whenReady()
  const storageSession = session.defaultSession
  const result = await storage(page, change, storageSession)
  // 将改动刷回原档案后再报告成功，不能用临时恢复窗口的空状态作基线。
  storageSession.flushStorageData()
  return result
}
