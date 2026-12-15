import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { test } from 'node:test'
import { runInNewContext } from 'node:vm'
import { readBrowserSource } from '../../../src/windows/browserSource.ts'

// 仅读取夹具内的合成偏好，测试不连接用户的档案或历史站点。
const preferences = {
  defaultFilter: 'enabled', localSort: 'status', showModDetails: true,
  autoEnableOnImport: false, confirmBatchDisable: true, defaultRemoteSource: 'github',
  defaultRemoteSort: 'likes', autoEnableRemoteInstall: false, organizeByCategory: true,
}
const loopback = { address: 'http://127.0.0.1:6881/', storageKey: 'http://127.0.0.1:6881/' }
const file = { address: 'file:///app/.output/public/index.html', storageKey: 'file:///' }

function probe(source, { intercept = true, committedKey = source.storageKey, stuck = false } = {}) {
  // 读取窗口必须与拥有数据的主窗口共享这一个分区。
  const owner = Object.assign(new EventEmitter(), { session: Object.freeze({}) })
  const contents = Object.assign(new EventEmitter(), { session: owner.session, setWindowOpenHandler() {} })
  const protocol = contents.debugger = new EventEmitter()
  // 保存每个协议请求，确认页面执行前已应用隔离设置。
  const commands = new Map()
  let destroyed = false, loaded, answer, blocked, evaluated = false
  protocol.attach = () => assert.equal(loaded, 'about:blank')
  protocol.sendCommand = async (name, data) => {
    commands.set(name, data)
    if (name === 'Page.getFrameTree') return { frameTree: { frame: { id: 'frame' } } }
    if (name === 'Fetch.fulfillRequest') answer = data
    if (name === 'Fetch.failRequest') blocked = data
    if (name === 'Storage.getStorageKeyForFrame') return { storageKey: committedKey }
    if (name === 'Page.createIsolatedWorld') return { executionContextId: 57 }
    // 在模拟的隔离世界运行真正的打包适配器，避免以假快照掩盖 DOM 来源错误。
    if (name === 'Runtime.evaluate') {
      evaluated = true
      if (stuck) return new Promise(() => {})
      assert.equal(data.contextId, 57)
      const space = {
        document: { body: { textContent: Buffer.from(answer.body, 'base64').toString() } }, location: { href: loaded },
        // 合成响应的文档标记进入实际表达式；地址相同但响应错误仍会失败。
        indexedDB: { databases: async () => [] },
        localStorage: { length: 1, key: () => 'ssmt4.mod-preferences.v1', getItem: () => JSON.stringify(preferences) },
      }
      const value = await runInNewContext(data.expression, space)
      return { result: { type: 'string', value } }
    }
    return {}
  }
  contents.getURL = () => loaded
  const window = {
    webContents: contents, isDestroyed: () => destroyed, destroy: () => { destroyed = true },
    async loadURL(address) {
      loaded = address
      if (address === 'about:blank') return
      // 请求必须在导航前被目标独占拦截；此夹具不允许隐式放行。
      assert.equal(address, source.address)
      const serviceWorker = commands.get('Network.setBypassServiceWorker')
      const network = commands.get('Network.emulateNetworkConditions')
      const scripts = commands.get('Emulation.setScriptExecutionDisabled')
      const fetch = commands.get('Fetch.enable')
      assert.equal(serviceWorker?.bypass, true)
      assert.equal(network?.offline, true)
      assert.equal(scripts?.value, true)
      assert.deepEqual(fetch?.patterns, [{ urlPattern: '*', requestStage: 'Request' }])
      const request = { resourceType: 'Document', frameId: 'frame', request: { method: 'GET', url: address } }
      // 即使子帧请求相同 URL，它也不能消费一次性的合成文档。
      if (intercept) protocol.emit('message', {}, 'Fetch.requestPaused', { ...request, requestId: 'article' })
      protocol.emit('message', {}, 'Fetch.requestPaused', { ...request, requestId: 'child', frameId: 'other' })
    },
  }
  // 历史来源从无预加载的隐藏窗口读取，不借用有应用桥的主窗口。
  function createWindow({ show, webPreferences }) {
    assert.equal(show, false)
    assert.equal(webPreferences.session, owner.session)
    assert.equal(webPreferences.sandbox, true)
    assert.equal(webPreferences.nodeIntegration, false)
    assert.equal(webPreferences.preload, undefined)
    return window
  }
  return { createWindow, owner, window, outcome: () => ({ answer, blocked, evaluated }) }
}

for (const source of [loopback, file]) test(`reads ${new URL(source.address).protocol} in a single inert document with the existing adapter`, async () => {
  const fixture = probe(source)
  const result = await readBrowserSource({ ...fixture, source })
  const snapshot = JSON.parse(result)
  assert.deepEqual(snapshot, {
    records: { 'mod-preferences': { formatVersion: 1, preferences } }, unreadable: [], credentials: [],
  })
  const { answer, blocked } = fixture.outcome()
  assert.equal(answer.requestId, 'article')
  // 即使后续释放了脚本限制，合成响应仍不能请求外部子资源。
  assert.ok(answer.responseHeaders.some(({ name, value }) => name === 'Content-Security-Policy' && value.includes("default-src 'none'")))
  assert.deepEqual(blocked, { requestId: 'child', errorReason: 'BlockedByClient' })
  assert.equal(fixture.window.isDestroyed(), true)
})

test('does not read an unfulfilled request or an unexpected storage partition', async () => {
  // 提前拒绝时不允许适配器碰存储，即使该地址返回内容。
  for (const settings of [{ intercept: false }, { committedKey: 'http://127.0.0.1:6882/' }]) {
    const fixture = probe(loopback, settings)
    await assert.rejects(readBrowserSource({ ...fixture, source: loopback }), /BROWSER_SOURCE_UNAVAILABLE/)
    assert.equal(fixture.outcome().evaluated, false)
    assert.equal(fixture.window.isDestroyed(), true)
  }
})

test('a hung snapshot destroys the target instead of returning empty storage', async () => {
  // 卡住的渲染器只会使读取失败，不能把空对象回传成有效观测。
  const fixture = probe(loopback, { stuck: true })
  await assert.rejects(readBrowserSource({ ...fixture, source: loopback, timeout: 20 }), /BROWSER_SOURCE_UNAVAILABLE/)
  assert.equal(fixture.window.isDestroyed(), true)
})

test('a main-frame navigation releases the historical reading target', async () => {
  // 原主文档已离开，挂起的探测必须中止而不是向新页面交付旧数据。
  const fixture = probe(loopback, { stuck: true })
  const reading = readBrowserSource({ ...fixture, source: loopback })
  fixture.owner.emit('did-start-navigation', { isMainFrame: true, isSameDocument: false })
  await assert.rejects(reading, /BROWSER_SOURCE_UNAVAILABLE/)
  assert.equal(fixture.window.isDestroyed(), true)
})
