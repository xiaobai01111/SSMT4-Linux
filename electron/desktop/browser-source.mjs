import { browserStorageSource } from '../../src/shared/browser-storage/records.mjs'
import { webAddress } from '../../src/shared/web-address.ts'
import runtime from '../shared/game-runtime-defaults.json' with { type: 'json' }

const marker = 'ssmt4-browser-source'
// 只交付无脚本、无资源权限且不进入缓存的合成文档；站点内容无需加载。
const documentResponse = {
  responseCode: 200,
  responseHeaders: [
    { name: 'Content-Type', value: 'text/html; charset=utf-8' },
    { name: 'Content-Security-Policy', value: "default-src 'none'; base-uri 'none'; form-action 'none'" },
    { name: 'Cache-Control', value: 'no-store' },
  ],
  body: Buffer.from(marker).toString('base64'),
}
const unavailable = () => new Error('BROWSER_SOURCE_UNAVAILABLE')

async function openDocument(window, address, stop) {
  const protocol = window.webContents.debugger
  // 空白页先启动渲染进程；只对本目标禁用网络、页面脚本和 Service Worker。
  await window.loadURL('about:blank')
  protocol.attach('1.3')
  await protocol.sendCommand('Network.enable')
  await protocol.sendCommand('Network.setBypassServiceWorker', { bypass: true })
  await protocol.sendCommand('Network.emulateNetworkConditions', {
    offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0,
  })
  await protocol.sendCommand('Emulation.setScriptExecutionDisabled', { value: true })
  const frame = (await protocol.sendCommand('Page.getFrameTree')).frameTree.frame.id
  // 保留顶层帧身份，子帧即使请求同一地址也不能取得合成响应。
  let response
  protocol.on('message', (_event, method, ...details) => {
    if (method !== 'Fetch.requestPaused') return
    const [paused, sessionId] = details
    // 附属目标不属于这个调试会话的主文档。
    if (sessionId) return
    const { requestId, request, resourceType, frameId } = paused
    // 不放行任何真实请求；只给这一主文档提供一次空白的本地响应。
    if (!response && frameId === frame && resourceType === 'Document' && request.method === 'GET' && request.url === address) {
      response = protocol.sendCommand('Fetch.fulfillRequest', { requestId, ...documentResponse })
      response.catch(stop)
    } else void protocol.sendCommand('Fetch.failRequest', { requestId, errorReason: 'BlockedByClient' }).catch(stop)
  })
  await protocol.sendCommand('Fetch.enable', { patterns: [{ urlPattern: '*', requestStage: 'Request' }] })
  // 导航在拦截就绪后发起；收到响应不代表所导航的地址已经提交。
  await window.loadURL(address)
  if (!response || window.webContents.getURL() !== address) throw unavailable()
  await response
  return frame
}

async function snapshot(window, { address, storageKey }, stop) {
  const protocol = window.webContents.debugger
  const frameId = await openDocument(window, address, stop)
  // 位置相同还不够：只接受该来源的第一方存储键，不能采信隔离分区。
  const committed = await protocol.sendCommand('Storage.getStorageKeyForFrame', { frameId })
  if (committed.storageKey !== storageKey) throw unavailable()
  // 只在已交付的隔离文档执行随应用打包的只读适配器，绝不注入业务页面。
  await protocol.sendCommand('Emulation.setScriptExecutionDisabled', { value: false })
  const { executionContextId } = await protocol.sendCommand('Page.createIsolatedWorld', { frameId, worldName: marker })
  const { result, exceptionDetails } = await protocol.sendCommand('Runtime.evaluate', {
    contextId: executionContextId, awaitPromise: true, returnByValue: true,
    expression: `(async () => {
      if (location.href !== ${JSON.stringify(address)} || document.body?.textContent !== ${JSON.stringify(marker)}) {
        throw new Error('BROWSER_STORAGE_ORIGIN');
      }
      const adapter = ${browserStorageSource(webAddress, runtime)};
      return JSON.stringify(await adapter.snapshot({ idb: indexedDB, local: () => localStorage }));
    })()`,
  })
  if (exceptionDetails || result?.type !== 'string') throw unavailable()
  return result.value
}

export async function readBrowserSource({ owner, source, createWindow, timeout = 10000 }) {
  // 使用原档案的会话，而不是读取用户数据目录或临时恢复档案。
  const session = owner.session
  const window = createWindow({ show: false, webPreferences: {
    session, sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false,
  } })
  let stop, timer
  const departing = (event, ...legacy) => {
    // 兼容 Electron 旧版位置参数与新版事件字段；片段变化不撤销原文档。
    const [, sameDocument, mainFrame] = legacy
    if ((event.isMainFrame ?? mainFrame) && !(event.isSameDocument ?? event.isInPlace ?? sameDocument)) stop()
  }
  try {
    const contents = window.webContents
    if (contents.session !== session) throw unavailable()
    // 默认不开放弹窗或文档发起的导航，防止读取目标变成普通网页。
    contents.setWindowOpenHandler(() => ({ action: 'deny' }))
    for (const event of ['will-frame-navigate', 'will-redirect']) contents.on(event, event => event.preventDefault())
    // 主窗口退出、目标进程崩溃或协议失联都不得产生空快照。
    const interrupted = new Promise((_resolve, reject) => {
      stop = () => reject(unavailable())
      timer = setTimeout(stop, timeout)
      owner.once('destroyed', stop)
      owner.on('did-start-navigation', departing)
      contents.once('render-process-gone', stop)
      contents.debugger.once('detach', stop)
    })
    return await Promise.race([interrupted, snapshot(window, source, stop)])
  } finally {
    // 成功和失败都结束目标；避免存储句柄或导航监听活到下一次读取。
    clearTimeout(timer)
    if (stop) {
      owner.removeListener('destroyed', stop)
      owner.removeListener('did-start-navigation', departing)
    }
    if (!window.isDestroyed()) window.destroy()
  }
}
