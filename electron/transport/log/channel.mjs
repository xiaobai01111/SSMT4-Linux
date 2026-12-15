import { boundLogFields } from '../../../src/shared/logFields.ts'
import { spawn } from 'node:child_process'
import { Socket } from 'node:net'
import { helperPath } from '../helper.mjs'
import { batchLimit, controlEnvelope, externalBatch, externalReceipt, frameBytes, handshake, parseReply, readReply, severeLogLevel, unwrap } from './log-wire.mjs'

const maxPending = 256
// 宿主已做完日志初始化。其套接字等待须短于 Rust 监督进程的退出上限。
const deadlines = { handshake: 5000, ack: 2000, drain: 2000, close: 2000 }
// 单帧拒收不会破坏帧同步；原因代码供游戏日志转发统计，不使用设备错误正文。
const eventFailures = new Map([
  ['invalid event', ['原生端拒绝日志事件', 'writerRejected']],
  ['busy', ['原生日志队列已满', 'writerDropped']],
  ['write failed', ['原生日志写入失败', 'writerUnavailable']],
])

function inheritedSocket() {
  // stdin 是宿主提供的双向 Unix socket，发送 EOF 后等待 Rust 端结束这条连接。
  const socket = new Socket({ fd: 0, readable: true, writable: true })
  const closed = new Promise(resolve => socket.once('close', failed => resolve(!failed)))
  return { input: socket, output: socket, closed, abort: () => socket.destroy() }
}

function childWriter(root) {
  // 私有写者继承桌面是否连接开发服务器的标志，不另设日志等级选项。
  // 独立进程组让 Electron 收到终端信号时仍能先排空管道。stdin EOF 仍由 Electron 管理。
  const child = spawn(helperPath(root), ['log-writer'], {
    stdio: ['pipe', 'pipe', 'inherit'],
    detached: true,
  })
  // 子进程退出状态和管道 EOF 独立到达，确认关闭时需要同时观察两者。
  const closed = new Promise(resolve => {
    child.on('error', () => resolve(false))
    child.once('close', code => resolve(code === 0))
  })
  return {
    input: child.stdout, output: child.stdin, closed,
    abort() {
      child.stdin.destroy()
      child.stdout.destroy()
      // 超时或协议失步后，进程不能继续持有本次会话的文件锁。
      if (child.pid) child.kill('SIGKILL')
    },
  }
}

function writerError(message, captureKind, delivery = 'notSent') {
  return Object.assign(new Error(message), { captureKind, delivery })
}

function withDeadline(task, timeMs, message) {
  let timer
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(writerError(message, 'writerTimeout')), timeMs)
  })
  return Promise.race([task, timeout]).finally(() => clearTimeout(timer))
}

function encodeEvent(payload) {
  let line
  try { line = JSON.stringify(payload) + '\n' }
  catch { throw writerError('日志事件无法编码', 'writerRejected') }
  if (Buffer.byteLength(line) > frameBytes) throw writerError('记录过长', 'writerRejected')
  return line
}

function channel(transport, link, timeouts) {
  const { output, closed, abort } = transport
  const { chunks, sessionId } = link
  let tail = Promise.resolve()
  let closing
  let queued = 0

  // 退出完成和故障断线可能早于下一次发送，空闲通道也需要报告异常关闭。
  void closed.then(() => {
    if (!closing) abort()
  })

  function ensureConnected() {
    if (!output.destroyed) return
    abort()
    throw writerError('原生日志管道已关闭', 'writerUnavailable')
  }

  async function exchange(line, limit) {
    await new Promise((resolve, reject) => output.write(line, error => error ? reject(new Error('原生日志管道写入失败')) : resolve()))
    return readReply(chunks, limit)
  }

  async function transmit(line, control, batchCount) {
    ensureConnected()
    const reply = withDeadline(exchange(line, control && !batchCount ? 1024 * 1024 : 512),
      timeouts.ack, '等待原生日志回执超时')
    const response = await reply.then(text => {
      if (batchCount) return externalReceipt(text, batchCount)
      return control ? parseReply(text) : text
    })
      .catch(error => {
        abort()
        // 报错、超时或回执无法校验，都不能证明对端未接收已发出的记录。
        throw Object.assign(error, { captureKind: error.captureKind ?? 'writerUnavailable', delivery: 'unconfirmed' })
      })
    if (control && !batchCount) return unwrap(response)
    if (batchCount && typeof response === 'object') return response
    if (response === 'ok') return
    // 有效的失败回执仍保持帧同步，可以继续尝试队列中的下一条记录。
    const failure = eventFailures.get(response)
    if (failure) throw writerError(...failure, 'confirmed')
    abort()
    throw writerError('原生日志回执无效', 'writerUnavailable', 'unconfirmed')
  }

  async function waitForEof() {
    // 拉取 EOF，确保处于暂停状态的可读端也能观察到 Rust 关闭连接。
    const remaining = await chunks.next()
    if (!remaining.done) throw new Error('原生日志管道关闭时仍有未配对的回执')
    if (!await closed) throw new Error('原生日志进程异常退出')
  }

  function enqueue(payload, control = false, batchCount = 0) {
    if (closing) throw writerError('日志通道不可用', 'writerUnavailable')
    ensureConnected()
    // 低等级日志不能占满最后的席位，控制帧与严重异常仍有机会入队。
    const body = payload.native ?? payload.electron ?? payload.external ?? payload
    const urgent = batchCount ? payload.args.events.some(event => severeLogLevel(event?.level)) : control || severeLogLevel(body.level)
    if (queued >= maxPending - (urgent ? 0 : 32)) throw writerError('日志队列已满', 'writerDropped')
    const line = encodeEvent(payload)
    queued += 1
    // 发送方收到属于自己的 ACK；尾 Promise 只跟踪所有已接受请求是否结束。
    const result = tail.then(() => transmit(line, control, batchCount)).finally(() => { queued -= 1 })
    tail = result.catch(() => {})
    return result
  }

  async function finish() {
    // 待确认的队列需要有界。EOF 之后单独等待宿主，直启 helper 此时可以继续归档。
    await withDeadline(tail, timeouts.drain, '等待原生日志队列关闭超时')
    ensureConnected()
    output.end()
    await waitForEof()
  }

  function closeAfterAcks() {
    closing ??= withDeadline(finish(), timeouts.close, '等待原生日志管道关闭超时')
      .catch(error => { abort(); throw error })
    return closing
  }

  function submitCommand(action, args) {
    const payload = controlEnvelope(action, args)
    if (action !== externalBatch) return enqueue(payload, true)
    // 批次保留通用管理封套，但不能借用管理请求的队列保留位。
    const events = args?.events
    if (!Array.isArray(events) || !events.length || events.length > batchLimit) {
      throw writerError('批量日志条数无效', 'writerRejected')
    }
    return enqueue(payload, true, events.length)
  }

  return {
    sessionId, close: closeAfterAcks,
    send: item => enqueue(boundLogFields(item)),
    native: item => enqueue({ native: boundLogFields(item) }),
    electron: item => enqueue({ electron: boundLogFields(item) }),
    external: item => enqueue({ external: boundLogFields(item) }),
    request: submitCommand,
  }
}

export async function connectLogChannel(transport, options = {}) {
  const { signal, onDisconnect, timeouts = deadlines } = options
  const { input, output } = transport
  // 独立写者同样遵守时限；维护过程异常或文件系统挂起不能阻止桌面退出。
  let aborted = false
  let opened = false
  const abort = () => {
    if (aborted) return
    aborted = true
    transport.abort()
    if (opened) onDisconnect?.()
  }
  // 写管可能在等待另一端回执时失败。销毁两端会同时唤醒等待中的读写。
  input.on('error', abort)
  if (input !== output) output.on('error', abort)
  const inputChunks = input[Symbol.asyncIterator]()
  const chunks = { async next() {
    // 套接字错误可能附带地址和系统路径，交付状态不依赖这些原文。
    try { return await inputChunks.next() } catch { throw new Error('原生日志管道读取失败') }
  } }
  // 页面尚未创建时也允许退出，取消握手同时回收自启动的日志子进程。
  signal?.addEventListener('abort', abort, { once: true })
  if (signal?.aborted) abort()
  try {
    const reply = await withDeadline(readReply(chunks), timeouts.handshake, '等待原生日志握手超时')
    const link = handshake(reply)
    opened = true
    return channel({ ...transport, abort }, { chunks, ...link }, timeouts)
  } catch {
    // 握手失败包含子进程路径或原始回执时，也只向主进程返回静态诊断。
    abort()
    throw new Error('原生日志握手失败')
  } finally {
    signal?.removeEventListener('abort', abort)
  }
}

export async function openLogChannel(root, options) {
  if (options?.reconnect && Object.hasOwn(process.env, 'SSMT4_DESKTOP_BUSINESS')) throw new Error('原生日志连接已关闭')
  const transport = !options?.reconnect && process.env.SSMT4_LOG_SOCKET === 'stdin' ? inheritedSocket() : childWriter(root)
  return connectLogChannel(transport, options)
}
