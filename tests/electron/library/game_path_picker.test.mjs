import { windowPickers } from '../../../src/windows/pickers.ts'
import assert from 'node:assert/strict'
import test from 'node:test'
import { bindGamePathPicker } from '../../../electron/ipc/library/paths.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

function picker(showOpenDialog) {
  const page = new URL('file:///app/index.html')
  const mainFrame = { url: page.href + '#/games' }
  let handle
  // 捕获宿主在此窗口注册的处理器，而不是绕过授权函数直接调用选择逻辑。
  const contents = { mainFrame, ipc: { handle(channel, listener) {
    assert.equal(channel, 'ssmt4:choose-game-path')
    handle = listener
  } } }
  const window = { webContents: contents }
  // 注入实际前端回调，测试替身只代替操作系统的文件对话框。
  bindGamePathPicker(window.webContents, page, windowPickers({ showOpenDialog }, window).gamePath)
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  return { handle, window, logs, event: { sender: contents, senderFrame: mainFrame } }
}

test('选择器只接受当前主帧的单一文件或目录类别', async () => {
  const calls = []
  const path = '/chosen by user/游戏'
  const { handle, window, event } = picker((owner, options) => {
    calls.push([owner, options])
    return { canceled: false, filePaths: [path] }
  })
  // 即便子帧的 URL 与受信任页面相同，也不能弹出系统对话框。
  const unavailable = { status: 'unavailable' }
  assert.deepEqual(await handle({ ...event, senderFrame: { ...event.senderFrame } }, 'file'), unavailable)
  // 拒绝额外选项、任意路径和原型键；非法请求不得触达原生接口。
  for (const args of [[], ['openFile'], ['/tmp'], ['constructor'], [{ kind: 'file' }], ['file', '/tmp']]) {
    assert.deepEqual(await handle(event, ...args), unavailable)
  }
  for (const kind of ['file', 'directory']) assert.deepEqual(await handle(event, kind), { status: 'selected', path })
  assert.deepEqual(calls, [[window, { properties: ['openFile'] }], [window, { properties: ['openDirectory'] }]])
})

test('取消不返回路径，系统异常和窗口导航不泄露已选路径', async () => {
  const canceled = picker(() => ({ canceled: true, filePaths: ['/private'] }))
  // 即便系统回执带有路径，取消标志仍优先于路径字段。
  assert.deepEqual(await canceled.handle(canceled.event, 'file'), { status: 'canceled' })
  assert.deepEqual(canceled.logs, [])
  const failed = picker(() => { throw new Error('/private') })
  const reply = await failed.handle(failed.event, 'file')
  assert.equal(reply.status, 'unavailable')
  assert.equal(failed.logs.length, 1)
  assert.equal(reply.operationId, failed.logs[0].operationId)
  assert.doesNotMatch(reply.error, /\/private/)
  // 等待用户选择时替换了当前文档，即使返回有效路径也不得交付。
  const stale = picker(() => {
    stale.event.senderFrame.url = 'file:///other/index.html'
    return { canceled: false, filePaths: ['/private'] }
  })
  assert.deepEqual(await stale.handle(stale.event, 'file'), { status: 'unavailable' })
  assert.deepEqual(stale.logs, [])
})
