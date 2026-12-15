import assert from 'node:assert/strict'
import test from 'node:test'
import { bindWindowDiagnostics } from '../../../electron/ipc/diagnostics/bindings.mjs'
import { ipcWindow } from '../fixtures/coverage-ipc.mjs'

test('控制台转发遭拒时只调用安全的传输提示，退出时不再报告', async t => {
  const { contents, page } = ipcWindow()
  // Chromium 控制台事件送到窗口监听器，不经过渲染器的诊断通道。
  const listeners = new Map()
  contents.on = (name, handler) => listeners.set(name, handler)
  contents.getOSProcessId = () => 42
  let quitting = false
  const reportTransportFault = t.mock.fn()
  const send = t.mock.fn(async () => { throw new Error('private-transport-detail') })
  bindWindowDiagnostics(contents, page, { logger: { send }, language: () => 'zh-CN', reportTransportFault, quitting: () => quitting })
  const onConsole = listeners.get('console-message')
  assert.ok(onConsole, '窗口未绑定 Chromium 控制台事件')
  const details = {
    level: 'warning', frame: contents.mainFrame, message: '控制台警告', lineNumber: 27,
    sourceId: 'https://user:renderer-auth@example.test/src/App.vue?token=renderer-query',
  }
  // 相同 URL 的子帧也无权借窗口记录 Chromium 输出。
  await onConsole({ ...details, frame: { url: contents.mainFrame.url } })
  assert.equal(send.mock.callCount(), 0)
  await onConsole(details)
  assert.equal(send.mock.callCount(), 1)
  assert.equal(send.mock.calls[0].arguments[0].file, 'https://example.test/src/App.vue')
  assert.equal(send.mock.calls[0].arguments[0].line, 27)
  // 传输提示不应携带原始拒绝、控制台内容或任何可能含敏感信息的参数。
  assert.deepEqual(reportTransportFault.mock.calls.map(call => call.arguments), [[]])
  // 正常关窗仍可交付已发出的诊断，但不能因写者排空再提示故障。
  quitting = true
  await onConsole(details)
  assert.equal(send.mock.callCount(), 2)
  assert.equal(reportTransportFault.mock.callCount(), 1)
})
