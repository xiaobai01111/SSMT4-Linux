import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { PassThrough, Readable } from 'node:stream'
import test from 'node:test'
import { processStatus } from '../../library/game-runtime/process-status.mjs'
import { drainGameLog, drainNativeLog } from '../../shared/native-log.mjs'

function run(script) {
  const child = spawn(process.execPath, ['-e', script], { stdio: ['ignore', 'ignore', 'pipe'] })
  return processStatus(child)
}

test('子进程标准错误按类别汇报，超额输出可排空且正文不进入回执', async () => {
  // 写入量大于内核管道容量；若只读前缀不排空，子进程无法正常结束。
  const output = 'permission denied: sensitive_value' + 'X'.repeat(64)
  const script = 'process.stderr.write(' + JSON.stringify(output) + '.repeat(2048)); process.exitCode = 41'
  const status = await run(script)
  assert.equal(status, '41 · 权限不足')
  // 未匹配的原文均属于私有诊断，只留下实际退出状态。
  const unknown = await run("process.stderr.write('private_input'); process.exitCode = 2")
  assert.equal(unknown, 2)
  const success = await run("process.stderr.write('permission denied')")
  assert.equal(success, 0)
})

const row = { module: 'runtime', event: 'output', message: '后续记录正常解码' }
const summary = { module: 'process', event: 'host_stderr', level: 'WARNING', channel: 'stderr', message: '省略未分类的原生助手输出' }

test('完整的原生助手日志正常交付，不产生传输告警', async t => {
  const warnings = t.mock.method(console, 'warn', () => {})
  const received = []
  const stream = Readable.from([Buffer.from(JSON.stringify(row) + '\n')])
  // 提交成功不要求特定回执值；这里的回调返回数组长度。
  assert.deepEqual(await drainNativeLog(stream, event => received.push(event)), [])
  assert.deepEqual(received, [row])
  assert.equal(warnings.mock.callCount(), 0)
})

test('原生助手的日志写入被拒后继续排空，仅报告固定传输摘要', async t => {
  const secret = 'private-native-output'
  const bytes = Buffer.from(JSON.stringify(row))
  // 故意在中文字符中间分块；不完整的末尾即使是有效 JSON 也不能作为规范记录。
  const split = bytes.indexOf(Buffer.from('后')) + 1
  // 分两块跨过帧长限制，必须继续找换行才能恢复后面的合法记录。
  const stream = Readable.from([
    Buffer.from(secret + '\n'), Buffer.alloc(64 * 1024, 'x'), Buffer.from('x\n'),
    bytes.subarray(0, split), bytes.subarray(split), Buffer.from('\n'), bytes,
  ])
  const received = []
  const warnings = t.mock.method(console, 'warn', () => {})
  const warningsByKind = await drainNativeLog(stream, async event => {
    received.push(event)
    if (received.length === 1) throw Object.assign(new Error(secret), { captureKind: 'writerRejected' })
  })
  assert.deepEqual(warningsByKind, [{ kind: 'relayUnavailable' }, { kind: 'writerRejected', count: 1 }])
  // 无效、超长和未终止的帧只提供固定分类；中间完整记录仍送到写者。
  assert.deepEqual(received, [summary, summary, row, summary])
  assert.equal(warnings.mock.callCount(), 1)
  assert.match(warnings.mock.calls[0].arguments[0], / WARNING \[electron\.ipc\] 原生助手日志转发不完整：relayUnavailable、writerRejected=1$/)
})

test('原生助手断管保留已观察到的写者计数，不回显底层错误', async t => {
  const warnings = t.mock.method(console, 'warn', () => {})
  const stream = new PassThrough()
  const delivered = drainNativeLog(stream, () => {
    // 等到完整帧已经提交才断开管道，以区分独立观察到的两个失败。
    stream.destroy(new Error('/private/relay'))
    throw new Error('/private/writer')
  })
  // 测试须先成功写入完整帧；只在该帧提交时由对端主动断开。
  await new Promise((resolve, reject) => stream.write(JSON.stringify(row) + '\n', error => error ? reject(error) : resolve()))
  // 断管无法推断还有多少帧未读取，只报告不可用标记。
  assert.deepEqual(await delivered, [{ kind: 'writerUnavailable', count: 1 }, { kind: 'relayUnavailable' }])
  assert.equal(warnings.mock.callCount(), 1)
  assert.doesNotMatch(warnings.mock.calls[0].arguments[0], /private/)
})

const gameRow = { ...row, level: 'INFO' }
const wire = events => Buffer.from(events.map(event => JSON.stringify(event) + '\n').join(''))
const receipt = events => ({ accepted: events.length, dropped: 0, rejected: 0 })

test('游戏日志按条数与 UTF-8 封套字节分批，超长单条不妨碍邻条或 EOF', async t => {
  t.mock.method(console, 'warn', () => {})
  const frames = []
  const frame = events => JSON.stringify({ v: 2, action: 'externalBatch', args: { events } }) + '\n'
  const blank = { ...gameRow, rawMessage: '' }
  const room = 64 * 1024 - Buffer.byteLength(frame([blank]))
  // 批量限长包含中文占用的多字节以及换行，输入的单条封套比输出批量封套短。
  const exact = { ...blank, rawMessage: '雪'.repeat(Math.floor(room / 3)) + 'x'.repeat(room % 3) }
  const oversized = { ...exact, rawMessage: exact.rawMessage + '\n' }
  const first = Array.from({ length: 65 }, (_, i) => ({ ...gameRow, message: `开始 ${i}` }))
  const tail = { ...gameRow, message: '最后一条' }
  const warnings = await drainGameLog(Readable.from([wire([...first, exact, oversized, tail])]), events => {
    frames.push(events)
    return receipt(events)
  })
  assert.deepEqual(frames, [first.slice(0, 64), first.slice(64), [exact], [tail]])
  assert.equal(Buffer.byteLength(frame(frames[2])), 64 * 1024)
  assert.deepEqual(warnings, [{ kind: 'writerRejected', count: 1 }])
})

test('独立排空游戏日志，待回执时维持有界队列并为严重事件保留空间', async t => {
  t.mock.method(console, 'warn', () => {})
  const first = Promise.withResolvers()
  const ack = Promise.withResolvers()
  const eof = Promise.withResolvers()
  const ordinary = Array.from({ length: 520 }, (_, i) => ({ ...gameRow, message: `普通 ${i}` }))
  const severe = Array.from({ length: 65 }, (_, i) => ({ ...gameRow, level: 'ERROR', message: `严重 ${i}` }))
  async function* input() {
    yield wire([gameRow])
    // 输入端仍开着，低频第一条不能等后续事件或 EOF 才送出。
    await first.promise
    yield wire([...ordinary, ...severe])
    eof.resolve()
  }
  const batches = []
  const draining = drainGameLog(input(), async events => {
    batches.push(events)
    if (batches.length === 1) {
      first.resolve()
      await ack.promise
    }
    return receipt(events)
  })
  await eof.promise
  // 迟迟收不到 ACK 的写者不应阻止上游读取，也不能收到并行的同源请求。
  assert.deepEqual(batches, [[gameRow]])
  ack.resolve()
  const warnings = await draining
  const delivered = batches.flat().slice(1)
  assert.deepEqual(delivered.filter(event => event.level === 'ERROR'), severe)
  const received = delivered.filter(event => event.level === 'INFO')
  const messages = new Set(received.map(event => event.message))
  assert.ok(received.length < ordinary.length)
  assert.deepEqual(received, ordinary.filter(event => messages.has(event.message)))
  assert.deepEqual(warnings, [{ kind: 'writerDropped', count: ordinary.length - received.length }])
})
