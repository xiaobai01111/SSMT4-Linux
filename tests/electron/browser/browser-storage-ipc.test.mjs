import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { test } from 'node:test'
import { bindBrowserStorage } from '../../../electron/ipc/recovery/browser-storage.mjs'
import { storageOrigin } from '../../../src/shared/browserStorage/desktop.ts'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

const empty = { records: {}, unreadable: [], credentials: [] }

test('一次观测只能应答一次，已超时的同阶段回执不能完成下一次核对', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const page = 'http://127.0.0.1:3180/'
  const contents = Object.assign(new EventEmitter(), { mainFrame: { url: page }, isDestroyed: () => false })
  let handler
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const phases = [], readings = []
  contents.ipc = { handle: (_channel, fn) => { handler = fn } }
  contents.send = (_channel, phase) => phases.push(phase)
  // 只延迟原生助手，本次答复所属的等待槽由真实通道分配。
  const binding = bindBrowserStorage(contents, page, { root: '/app', sessionId: 'session', native: (_root, { args }) => {
    if (args.at(-1) === 'start') return { mode: 'normal' }
    const pending = Promise.withResolvers()
    readings.push(pending)
    return pending.promise
  } })
  assert.deepEqual(await handler(event, 'start', empty), { mode: 'normal' })
  const first = binding.check()
  const oldReply = handler(event, 'check', empty)
  assert.equal(await handler(event, 'check', empty), null)
  assert.equal(readings.length, 1)
  t.mock.timers.tick(13000)
  assert.equal(await first, false)
  // 即使动作和来源完全相同，第一份迟到的回执也不能替新请求放行。
  const second = binding.check()
  readings[0].resolve({ mode: 'normal' })
  assert.equal(await oldReply, null)
  const nextReply = handler(event, 'check', empty)
  assert.equal(readings.length, 2)
  readings[1].resolve({ mode: 'normal' })
  assert.deepEqual(await nextReply, { mode: 'normal' })
  assert.equal(await second, true)
  assert.deepEqual(phases, ['check', 'check'])
})

test('only the trusted main document can attest or write; reload starts a new renderer handshake', async () => {
  const page = 'http://127.0.0.1:3180/'
  const change = '26b7833c-b564-4ce4-9512-4e13756564c0'
  const contents = Object.assign(new EventEmitter(), { mainFrame: { url: page }, isDestroyed: () => false })
  let handler, pendingStart, flushes = 0
  const calls = []
  contents.ipc = { handle: (_channel, run) => { handler = run } }
  const onClosed = () => { flushes++ }
  // 伪造子帧的 URL 与主帧相同，身份检查仍必须失败。
  const main = () => ({ sender: contents, senderFrame: contents.mainFrame })
  contents.send = (_channel, phase) => { void handler(main(), phase, empty) }
  const binding = bindBrowserStorage(contents, page, { root: '/app', sessionId: 'session', onClosed, native: async (_root, { args, input }) => {
    const snapshot = JSON.parse(input)
    calls.push([args, snapshot])
    if (args[0] === 'browser-data') return { value: [], private: snapshot }
    if (args[0] === 'browser-prepare') return { change, private: snapshot }
    if (args[0] === 'browser-finish') return { ok: true, private: snapshot }
    if (args.at(-1) === 'start' && pendingStart) await pendingStart.promise
    // 启动握手只交付资源等待标记，不暴露报告的项目或将其当作档案异常。
    return { mode: 'normal', resourcePending: calls.length === 1, items: [{ private: 'never-forwarded' }] }
  } })
  assert.equal(await handler({ sender: contents, senderFrame: { url: page } }, 'start', empty), null)
  contents.mainFrame.url = 'http://127.0.0.1:3181/'
  assert.equal(await handler(main(), 'start', empty), null)
  // 已导航的页面无权封存旧会话，主进程也不应替它生成空报告。
  const inaccessible = await binding.close()
  assert.equal(inaccessible, false)
  contents.mainFrame.url = page
  assert.equal(await handler(main(), 'close', empty), null)
  assert.equal(await handler(main(), 'start', { ...empty, records: { 'draft:game:../../etc': { formatVersion: 1 } } }), null)
  assert.deepEqual(await handler(main(), 'start', empty), { mode: 'normal', resourcePending: true })
  // 写入的私有内容不进入回执，结束时只接受助手签发的规范票据或显式 null。
  const edit = { role: 'bookmarks', edit: null }
  assert.deepEqual(await handler(main(), 'data', edit), { value: [], unprotected: false })
  assert.deepEqual(calls.at(-1), [['browser-data', 'session', 'http://127.0.0.1:3180'], edit])
  assert.equal(await handler(main(), 'prepare', { role: 'bookmarks', before: null, after: {} }), null)
  assert.equal(await handler(main(), 'finish', { role: 'mod-preferences', change, actual: {} }), null)
  const role = 'draft:preview', after = { formatVersion: 1 }
  assert.deepEqual(await handler(main(), 'prepare', { role, before: null, after }), { change })
  assert.equal(await handler(main(), 'finish', { role, change: '-'.repeat(36), actual: after }), null)
  assert.deepEqual(await handler(main(), 'finish', { role, change, actual: after }), { ok: true })
  assert.equal(await binding.check(), true)
  assert.equal(await handler(main(), 'start', empty), null)
  // reload 会销毁旧握手；只有新文档完成握手后才允许封存。
  contents.emit('did-start-navigation', {}, page, false, true)
  assert.equal(await handler(main(), 'start', empty), null)
  contents.emit('did-navigate')
  pendingStart = Promise.withResolvers()
  const started = handler(main(), 'start', empty)
  const closed = binding.close()
  assert.equal(flushes, 0)
  pendingStart.resolve()
  assert.deepEqual(await started, { mode: 'normal' })
  assert.equal(await closed, true)
  assert.equal(flushes, 1)
  // 桌面只走压缩后的窗口回执通道，不能索取整份恢复报告。
  assert.deepEqual(calls[0][0], ['browser-window', 'session', 'http://127.0.0.1:3180', 'start'])
  // 真实端口参与 origin 身份，哈希路由则不会拆出新档案。
  assert.equal(storageOrigin('file:///app/.output/public/index.html#/settings'), 'file://')
  assert.notEqual(storageOrigin('http://127.0.0.1:3181/'), storageOrigin(page))
  assert.throws(() => storageOrigin('https://example.org/'))
})

test('浏览器存储故障只公开诊断号，重试可恢复握手', async () => {
  const page = 'http://127.0.0.1:3180/'
  let invoke, recovery = 0
  const contents = Object.assign(new EventEmitter(), {
    mainFrame: { url: page }, isDestroyed: () => false, ipc: { handle: (_channel, handler) => { invoke = handler } },
  })
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const snapshot = { ...empty, records: { bookmarks: { formatVersion: 1, material: 'private-browser-record' } } }
  let result
  bindBrowserStorage(contents, page, { root: '/app', sessionId: 'session', onRecovery: () => recovery++,
    native: async (_root, { input }, operationId) => {
      if (result) return result
      // 助手的原因和额外字段可能含私有载荷，禁止跟随原生事件传给写者。
      throw Object.assign(new Error(input), { operationId: operationId ?? 'offline-helper-id', native: {
        operationId, level: 'FATAL', module: 'panic', event: 'panic', code: 'RUST_PANIC',
        file: 'src-rust/server/metadata/browser/command.rs', line: 75, cause: input, fields: { input },
      } })
    },
  })
  const start = () => invoke(event, 'start', snapshot)
  // 无会话写者时仍交回助手的编号，以免页面失去唯一的故障线索。
  assert.deepEqual(await start(), { operationId: 'offline-helper-id' })
  const logs = []
  attachDiagnostics(contents, { native: entry => logs.push(entry), electron: entry => logs.push(entry) })
  const failed = await start()
  assert.ok(failed.operationId)
  assert.deepEqual(failed, { operationId: logs[0].operationId })
  assert.deepEqual(await start(), failed)
  assert.equal(logs.length, 1)
  assert.equal(logs[0].level, 'FATAL')
  assert.equal(logs[0].line, 75)
  // 日志中允许保留定位信息，但不允许记录原始存储数据。
  const evidence = JSON.stringify(logs)
  assert.doesNotMatch(evidence, /private-browser-record/)
  // 业务库异常不能误触发档案隔离；换文档后仅本来源的确切问题触发重启。
  result = { mode: 'normal', needsAttention: true }
  assert.deepEqual(await start(), { mode: 'normal', needsAttention: true })
  assert.equal(recovery, 0)
  contents.emit('did-start-navigation', {}, page, false, true)
  contents.emit('did-navigate')
  // 单独的受限模式标签不是重启授权，必须由助手明确给出控制位。
  result = { mode: 'recovery' }
  assert.deepEqual(await start(), { mode: 'recovery' })
  assert.equal(recovery, 0)
  contents.emit('did-start-navigation', {}, page, false, true)
  contents.emit('did-navigate')
  result = { mode: 'recovery', restart: true }
  assert.deepEqual(await start(), { mode: 'recovery' })
  assert.equal(recovery, 1)
  assert.deepEqual(logs.map(entry => entry.level), ['FATAL', 'INFO'])
})
