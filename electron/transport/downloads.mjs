import { createConnection } from 'node:net'
import { isAbsolute } from 'node:path'

// 帧上限包含末尾的换行，不接受截断后恰好可以解析的 JSON。
const requestLimit = 4096
const replyLimit = 1024 * 1024

class DownloadServiceError extends Error {
  // 连接和帧失败只交付稳定编号，底层异常保留给日志，界面选择译文。
  constructor(errorCode, options) {
    super(errorCode, options)
    this.errorCode = errorCode
  }
}

export function invalidReply() {
  return new DownloadServiceError('DOWNLOAD_INVALID_REPLY')
}

function readFrame(stream, limit, timeout) {
  return new Promise((resolve, reject) => {
    const parts = []
    let length = 0
    const timer = setTimeout(() => fail(new DownloadServiceError('DOWNLOAD_TIMEOUT')), timeout)
    // 连接只承载一个请求，完成后解除监听，避免错误和 EOF 重复回调。
    function cleanup() {
      clearTimeout(timer)
      stream.off('data', data).off('end', end).off('error', error).off('close', end)
    }
    function fail(reason) { cleanup(); reject(reason) }
    function end() { fail(new DownloadServiceError('DOWNLOAD_INCOMPLETE_REPLY')) }
    function error(cause) { fail(new DownloadServiceError('DOWNLOAD_CONNECT', { cause })) }
    function data(part) {
      // 对整条消息应用上限，不能靠分块绕过帧长度校验。
      length += part.length
      if (length > limit) return fail(new DownloadServiceError('DOWNLOAD_REPLY_TOO_LARGE'))
      // 按原始字节计数，完整帧才解码；中文字符可能横跨两个 data 事件。
      parts.push(part)
      const newline = part.indexOf(10)
      if (newline === -1) return
      if (newline !== part.length - 1) return fail(invalidReply())
      cleanup()
      try { resolve(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(parts, length)))) }
      catch { reject(invalidReply()) }
    }
    stream.on('data', data).once('end', end).once('error', error).once('close', end)
  })
}

async function exchange(socket, envelope) {
  const frame = JSON.stringify(envelope) + '\n'
  if (Buffer.byteLength(frame) > requestLimit) throw new DownloadServiceError('DOWNLOAD_REQUEST_TOO_LARGE')
  const stream = createConnection({ path: socket })
  try {
    // 只发送一问，半关闭写端后仍等待这一条连接的唯一回执。
    const reading = readFrame(stream, replyLimit, 2000)
    stream.end(frame)
    return await reading
  } finally { stream.destroy() }
}

// 本轮套接字由 Rust 独占管理。窗口只持有发送能力，退出时停止接收并排空已经转发的请求。
export function downloadSocket(available) {
  const pending = new Set()
  const socket = process.env.SSMT4_DOWNLOAD_SOCKET
  let closed = false
  function dispatch(envelope) {
    // 连接失效时只报告传输错误，下载宿主的生命周期始终由 Rust 管理。
    if (closed) return { error: 'DOWNLOAD_SHUTDOWN', errorCode: 'DOWNLOAD_SHUTDOWN', expected: true }
    if (!available || socket === undefined) throw new DownloadServiceError('DOWNLOAD_NOT_READY')
    if (!isAbsolute(socket)) throw new DownloadServiceError('DOWNLOAD_INVALID_ADDRESS')
    // 响应有独立的时间上限，关闭等待不会被失联宿主无限延长。
    const reply = exchange(socket, envelope)
    pending.add(reply)
    return reply.finally(() => pending.delete(reply))
  }
  return {
    dispatch,
    async shutdown() {
      closed = true
      await Promise.allSettled(pending)
      return true
    },
  }
}
