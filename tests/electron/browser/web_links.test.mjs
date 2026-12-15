import assert from 'node:assert/strict'
import test from 'node:test'
import { bindWebLinks } from '../../../electron/ipc/bindings.mjs'
import { webAddress } from '../../../src/shared/webAddress.ts'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

test('常用网址只接受不含凭据的完整网页地址', () => {
  const url = 'https://example.org:8443/game?id=1#linux'
  assert.equal(webAddress(url), url)
  assert.equal(webAddress('HTTP://EXAMPLE.ORG:80'), 'http://example.org/')
  // 这些输入不应成为书签，也不能交给系统的文件或自定义协议处理器。
  for (const invalid of [null, 'example.org', '/game', 'file:///tmp/link', 'mailto:u@example.org',
    'https://user:pass@example.org/', 'https://example.org\\other', 'https://example.org/\npath']) {
    assert.equal(webAddress(invalid), null)
  }
})

test('只有当前应用主帧可打开网址，系统浏览器失败会返回页面', async () => {
  const page = new URL('file:///app/index.html')
  const frame = { url: page.href + '#/websites' }
  let invoke
  const contents = { mainFrame: frame, ipc: { handle(channel, handler) {
    assert.equal(channel, 'ssmt4:open-web-link')
    invoke = handler
  } } }
  const event = { sender: contents, senderFrame: frame }
  const opened = []
  const logs = []
  // 替代系统浏览器以核对实际交给桌面的地址，同时保留主进程的完整授权路径。
  const open = async url => { opened.push(url) }
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  bindWebLinks(contents, page, { open })
  // 地址相同的子帧仍是另一个调用方；应用文档被替换后，旧页面也不再获授权。
  assert.equal(await invoke({ ...event, senderFrame: { ...frame } }, 'https://example.org'), false)
  assert.equal(await invoke(event, 'file:///etc/hosts'), false)
  assert.equal(await invoke(event, 'https://example.org'), true)
  frame.url = 'https://example.org/'
  assert.equal(await invoke(event, 'https://example.org'), false)
  // 未经授权或地址无效的调用都不能触碰系统浏览器。
  assert.deepEqual(opened, ['https://example.org/'])
  // 系统没有可用处理器时，失败不会被误报为已打开。
  frame.url = page.href
  const failure = new Error('无默认浏览器')
  bindWebLinks(contents, page, { open: async () => { throw failure } })
  const rejected = await invoke(event, 'https://example.org')
  assert.deepEqual(logs.map(entry => entry.level), ['INFO', 'ERROR'])
  assert.equal(logs[1].cause, failure.message)
  // 页面和诊断记录须共享编号，方便用户从失败提示定位系统错误。
  assert.equal(rejected.operationId, logs[1].operationId)
  assert.equal(rejected.error, 'ELECTRON_WEB_LINK')
})
