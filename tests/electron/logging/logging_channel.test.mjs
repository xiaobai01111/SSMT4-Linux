import assert from 'node:assert/strict'
import { PassThrough } from 'node:stream'
import test from 'node:test'
import { connectLogChannel } from '../../../electron/transport/log/channel.mjs'

const sessionId = 'ac865098-0b97-41ee-b937-b2a5de25bf38'
const hello = `${JSON.stringify({ v:2, sessionId, levels: ['ERROR', 'WARN', 'DEBUG'] })}\n`
const entry = { level: 'ERROR', module: 'test', event: 'failure', message: '模拟故障' }
// 正常测试不依赖真实磁盘写入，较短的超时足以区分缺少回执的路径。
const timeouts = { handshake: 500, ack: 500, drain: 500, close: 500 }

function writer(exitDelay = 0) {
  const input = new PassThrough()
  const output = new PassThrough()
  const { promise: closed, resolve } = Promise.withResolvers()
  // 测试端在收到正常 EOF 后关闭回复端；异常销毁用独立状态模拟子进程失败。
  const finish = () => {
    input.end()
    resolve(true)
  }
  output.on('finish', () => {
    if (exitDelay) setTimeout(finish, exitDelay)
    else finish()
  })
  const abort = () => {
    input.destroy()
    output.destroy()
    resolve(false)
  }
  // 通过迭代器观察写入时序，测试可以按收到的帧逐个回复。
  const events = output[Symbol.asyncIterator]()
  const reply = line => input.write(line)
  return { input, output, closed, abort, events, reply }
}

async function nextEvent(peer) {
  const chunk = await peer.events.next()
  assert.equal(chunk.done, false)
  const line = chunk.value.toString('utf8')
  // 每个写入都应是独立的一行，业务文本内的换行须提前转义。
  assert.equal(line.indexOf('\n'), line.length - 1)
  return JSON.parse(line)
}

test('拆分握手后由宿主动态过滤，关闭等候队列中的回执', async () => {
  const peer = writer()
  const opening = connectLogChannel(peer, { timeouts })
  // Unix socket 和子进程管道都可能把一行分多次交付。
  peer.reply(hello.slice(0, 8))
  await new Promise(resolve => setImmediate(resolve))
  peer.reply(hello.slice(8))
  const channel = await opening
  assert.equal(channel.sessionId, sessionId)
  // 即使默认等级为 INFO，后续热配置仍可能启用 DEBUG；主进程不得拦截。
  const debug = channel.send({ ...entry, level: 'DEBUG' })
  assert.equal((await nextEvent(peer)).level, 'DEBUG')
  peer.reply('ok\n')
  await debug

  const first = channel.send({ ...entry, message: '第一行\n第二行' })
  const second = channel.send({ ...entry, level: 'WARNING' })
  // 重复关闭必须返回同一个屏障，而非再次对底层写管发送 EOF。
  const finishing = channel.close()
  const duplicateClose = channel.close()
  assert.equal(duplicateClose, finishing)
  assert.throws(() => channel.send(entry), /日志通道不可用/)
  // 关闭开始后不能再接收新记录，先前接受的两条仍需按序写完。
  const firstEvent = await nextEvent(peer)
  assert.equal(firstEvent.message, '第一行\n第二行')
  assert.equal(peer.output.writableEnded, false)
  peer.reply('ok\n')
  await first
  const secondEvent = await nextEvent(peer)
  assert.equal(secondEvent.level, 'WARNING')
  assert.equal(peer.output.writableEnded, false)
  peer.reply('ok\n')
  await Promise.all([second, finishing])
  assert.equal(peer.output.writableEnded, true)
})

test('有效的应用层错误回执不会错配下一次发送', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts })
  // 非法事件、过载和不可用各有独立原因，随后仍可接受成功回执。
  const failures = { 'invalid event': 'writerRejected', busy: 'writerDropped', 'write failed': 'writerUnavailable' }
  for (const [status, captureKind] of Object.entries(failures)) {
    const rejected = assert.rejects(channel.send(entry), { captureKind })
    const sent = await nextEvent(peer)
    assert.deepEqual(sent, entry)
    peer.reply(`${status}\n`)
    await rejected
  }
  // 成功回执必须对应新发送，不能沿用上一条失败的状态。
  const accepted = channel.send(entry)
  const sent = await nextEvent(peer)
  assert.deepEqual(sent, entry)
  peer.reply('ok\n')
  await accepted
  await assert.doesNotReject(() => channel.close())
})

test('DEBUG 断管时不会误报成功，并触发一次通道诊断', async t => {
  const peer = writer()
  const greeting = `${JSON.stringify({ v:2, sessionId, levels: ['ERROR', 'DEBUG'] })}\n`
  peer.reply(greeting)
  const onDisconnect = t.mock.fn()
  const channel = await connectLogChannel(peer, { timeouts, onDisconnect })
  const result = assert.rejects(channel.send({ ...entry, level: 'DEBUG' }), { captureKind: 'writerUnavailable' })
  const sent = await nextEvent(peer)
  assert.equal(sent.level, 'DEBUG')
  // 模拟真正写入之前原生进程异常退出，随后应拒绝继续排队。
  peer.input.end()
  await result
  assert.throws(() => channel.send(entry), { message: /日志管道已关闭/, captureKind: 'writerUnavailable' })
  await assert.rejects(() => channel.close(), /日志管道已关闭/)
  assert.equal(onDisconnect.mock.callCount(), 1)
})

test('回执停滞时关闭上限会中断当前请求和后续请求', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts: { ...timeouts, drain: 30 } })
  const pending = Promise.allSettled([channel.send(entry), channel.send(entry)])
  const sent = await nextEvent(peer)
  assert.deepEqual(sent, entry)
  // 子进程消费第一条消息后保持沉默，关闭无需等到每条发送各自超时。
  await assert.rejects(() => channel.close(), /关闭超时/)
  assert.deepEqual((await pending).map(result => result.status), ['rejected', 'rejected'])
  assert.equal(peer.output.destroyed, true)
})

test('发送队列满时明确丢弃，只有已发送但未确认的事件计为回执超时', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts: { ...timeouts, ack: 30 } })
  // 严重事件可填满保留席位；第一帧的回执停滞时，超额请求在写入前便被拒绝。
  const queued = Promise.allSettled(Array.from({ length: 256 }, () => channel.send(entry)))
  assert.throws(() => channel.send(entry), { captureKind: 'writerDropped' })
  assert.deepEqual(await nextEvent(peer), entry)
  // 一次回执超时会中止连接，连带受影响的是还未发出的请求。
  const [first, ...remaining] = await queued
  assert.equal(first.reason?.captureKind, 'writerTimeout')
  assert.ok(remaining.every(item => item.reason?.captureKind === 'writerUnavailable'))
})

test('握手缺失必选等级或被取消时拒绝使用通道', async () => {
  const bad = writer()
  // ERROR 是固定默认级别，握手中省略该值属于协议错误。
  const invalidGreeting = `${JSON.stringify({ v:2, sessionId, levels: ['WARN'] })}\n`
  bad.reply(invalidGreeting)
  await assert.rejects(connectLogChannel(bad, { timeouts }), /握手失败/)
  assert.equal(await bad.closed, false)

  const paused = writer()
  const cancel = new AbortController()
  // 窗口还未打开时也能取消握手，清理不依赖对端先回应。
  const rejected = assert.rejects(connectLogChannel(paused, { timeouts, signal: cancel.signal }), /握手失败/)
  cancel.abort()
  await rejected
  assert.equal(await paused.closed, false)
})

test('拒绝协议未发送的额外回执和超出帧长的记录', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts })
  // 转义换行会扩大 JSON 的字节数，所以使用编码后的长度限制。
  assert.throws(() => channel.send({ ...entry, unexpected: '\n'.repeat(32768) }), { message: /记录过长/, captureKind: 'writerRejected' })
  const cyclic = { ...entry }
  cyclic.unexpected = cyclic
  assert.throws(() => channel.send(cyclic), { captureKind: 'writerRejected' })
  const interrupted = assert.rejects(channel.send(entry), { message: /回执过长或格式无效/, captureKind: 'writerUnavailable' })
  const sent = await nextEvent(peer)
  assert.deepEqual(sent, entry)
  // 成对确认只允许一个回执，第二个不能缓冲为未来请求的确认。
  peer.reply('ok\nok\n')
  await interrupted
  assert.equal(await peer.closed, false)
})

test('损坏的管理回执不回显正文，已发送的操作仍记为未确认', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts })
  const result = assert.rejects(channel.request('storagePolicy', {}), {
    message: '原生日志回执无效', captureKind: 'writerUnavailable', delivery: 'unconfirmed',
  })
  await nextEvent(peer)
  peer.reply('private_socket_reply_input\n')
  await result
  assert.equal(await peer.closed, false)
})

test('独立写者也必须在握手和退出时限内交接', async () => {
  const peer = writer(100)
  const short = { ...timeouts, handshake: 10, close: 10 }
  await assert.rejects(connectLogChannel(peer, { timeouts: short }), /握手失败/)
  assert.equal(await peer.closed, false)
  const closing = writer(100)
  closing.reply(hello)
  const channel = await connectLogChannel(closing, { timeouts: short })
  // 握手成功不能证明写者能及时结束；这里单独断言关闭阶段。
  await assert.rejects(() => channel.close(), /关闭超时/)
  assert.equal(await closing.closed, false)
})

test('外部批次保留实际计数和明确拒收，断掉的回执不重放', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts })
  const events = [entry, { ...entry, line: 0 }, { ...entry, level: 'INFO' }]
  const submit = () => channel.request('externalBatch', { events })
  const denied = assert.rejects(submit(), { captureKind: 'writerRejected', delivery: 'confirmed' })
  assert.deepEqual(await nextEvent(peer), { v: 2, action: 'externalBatch', args: { events } })
  peer.reply('{"ok":false,"code":"INVALID"}\n')
  await denied
  const accepted = submit()
  await nextEvent(peer)
  const counts = { accepted: 1, dropped: 1, rejected: 1 }
  peer.reply(JSON.stringify({ ok: true, value: counts }) + '\n')
  assert.deepEqual(await accepted, counts)
  const interrupted = assert.rejects(submit(), { captureKind: 'writerUnavailable', delivery: 'unconfirmed' })
  const behind = assert.rejects(submit(), { captureKind: 'writerUnavailable', delivery: 'notSent' })
  await nextEvent(peer)
  // 对端决定接纳后仍可能在回执发完前失联，后续排队请求则没有发送。
  peer.input.end('{"ok":true,"value":')
  await Promise.all([interrupted, behind])
  assert.equal(await peer.closed, false)
})

test('批次回执少计一条时不能当作全部接纳或明确拒收', async () => {
  const peer = writer()
  peer.reply(hello)
  const channel = await connectLogChannel(peer, { timeouts })
  // 数量不守恒说明回执不足以结算；看似成功也不能推断漏掉的那条未写入。
  const result = assert.rejects(channel.request('externalBatch', { events: [entry, entry] }),
    { captureKind: 'writerUnavailable', delivery: 'unconfirmed' })
  await nextEvent(peer)
  peer.reply('{"ok":true,"value":{"accepted":1,"dropped":0,"rejected":0}}\n')
  await result
  assert.equal(await peer.closed, false)
})
