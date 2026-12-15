import { parseNativeReply } from './native.mjs'
import { openStream } from './streams.mjs'
import { operation } from './log/operation.mjs'

function openMedia(root, { url, method, headers, signal }, id) {
  signal.throwIfAborted()
  // 只转交请求地址、方法和区间，文件路径不出现在命令行。
  const input = JSON.stringify({ url, method, range: headers.get('range') })
  const { child, done } = openStream(root, ['ui-game-media'], { id, input })
  // 读者可能停在背压状态，取消时主动关管道，不等待下一次 pull。
  const cancel = () => { child.stdout.destroy(); child.kill() }
  signal.addEventListener('abort', cancel, { once: true })
  // 进程结束后解除对请求的引用，后续页面导航无需再取消此流。
  void done.then(() => signal.removeEventListener('abort', cancel))
  const chunks = child.stdout[Symbol.asyncIterator]()
  return { chunks, done, signal, cancel }
}

async function readHeader(channel) {
  let prefix = Buffer.alloc(0)
  // 只解码首行。二进制正文可与元数据同帧到达，也可包含任意数量的换行。
  for (;;) {
    const { done, value } = await channel.chunks.next()
    if (done) throw await channel.done ?? new Error('媒体助手未返回响应头')
    const end = value.indexOf(10)
    const part = end < 0 ? value : value.subarray(0, end)
    if (prefix.length + part.length > 8192) throw new Error('媒体助手响应头超长')
    prefix = Buffer.concat([prefix, part])
    if (end >= 0) return { header: parseNativeReply(prefix), rest: value.subarray(end + 1) }
  }
}

function forward(channel, rest, trace) {
  // 按 Chromium 的读取速度消费管道；取消读取或关闭请求都会停止原生助手。
  let cancelled = false
  return new ReadableStream({
    start(controller) { if (rest.length) controller.enqueue(rest) },
    async pull(controller) {
      try {
        const chunk = await channel.chunks.next()
        channel.signal.throwIfAborted()
        if (cancelled) return
        if (!chunk.done) return controller.enqueue(chunk.value)
        const failure = await channel.done
        // 子进程在写完部分正文后仍可能失败，不能把提前关闭当作成功。
        if (failure) throw failure
        if (cancelled) return
        controller.close()
        void trace.success(null)
      } catch (error) {
        channel.cancel()
        if (!cancelled && !channel.signal.aborted) void trace.failure(error)
        controller.error(channel.signal.reason ?? error)
      }
    },
    async cancel() {
      cancelled = true
      channel.cancel()
      await channel.done
    },
  })
}

export async function serveMedia(contents, request, root) {
  const trace = operation(contents, { module: 'game_library', event: 'read_media', code: 'GAME_LIBRARY' }, true)
  let channel
  try {
    channel = openMedia(root, request, trace.id)
    const { header, rest } = await readHeader(channel)
    request.signal.throwIfAborted()
    if (header.body) return new Response(forward(channel, rest, trace), header)
    // 无正文时也等待助手退出，避免漏掉原生读错误。
    const failure = await channel.done
    if (failure) throw failure
    const response = new Response(null, header)
    if (response.ok) void trace.success(null)
    return response
  } catch (error) {
    channel?.cancel()
    // 浏览器跳转和卸载产生的主动中止不计入文件故障。
    if (!request.signal.aborted) void trace.failure(error)
    return new Response(null, { status: 404 })
  }
}
