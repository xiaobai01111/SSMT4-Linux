import { constants } from 'node:fs'
import { open } from 'node:fs/promises'
import { extname } from 'node:path'
import { Readable } from 'node:stream'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

export const gameMediaScheme = 'ssmt4-game-media'
const mediaPrefix = gameMediaScheme + '://local/?'
const resourceTypes = new Set(['image', 'media'])
const mimeTypes = new Map([
  ['.png', 'image/png'], ['.apng', 'image/apng'], ['.jpg', 'image/jpeg'], ['.jpeg', 'image/jpeg'],
  ['.gif', 'image/gif'], ['.webp', 'image/webp'], ['.avif', 'image/avif'], ['.bmp', 'image/bmp'],
  ['.ico', 'image/x-icon'], ['.svg', 'image/svg+xml'], ['.mp4', 'video/mp4'], ['.m4v', 'video/mp4'],
  ['.webm', 'video/webm'], ['.ogv', 'video/ogg'], ['.ogg', 'video/ogg'], ['.mov', 'video/quicktime'],
])

function localPath(address) {
  // 查询参数保留文件名中的空格、中文、百分号及井号。原样使用解码后的绝对路径。
  if (!address.startsWith(mediaPrefix)) return undefined
  const path = new URL(address).searchParams.get('path')
  if (!path?.startsWith('/') || path.startsWith('//') || path.includes('\0')) return undefined
  return path
}

function requestedBytes(range, size) {
  if (!range) return { start: 0, end: size - 1 }
  const match = /^bytes=(\d*)-(\d*)$/i.exec(range)
  if (!match || !size) return null
  const [, first, last] = match
  // Chromium 用开放末端或固定区间预读视频，尾部区间也要按文件实际大小裁剪。
  const start = first ? Number(first) : Math.max(0, size - Number(last))
  const end = first && last ? Math.min(size - 1, Number(last)) : size - 1
  return start <= end ? { start, end } : null
}

function mediaResponse(request, file, { size, mime, trace }) {
  const range = request.headers.get('range')
  const span = requestedBytes(range, size)
  // 配置保存的是路径。文件可在应用外被替换，响应不写入浏览器磁盘缓存。
  const headers = {
    'accept-ranges': 'bytes',
    'cache-control': 'no-store',
    'content-type': mime,
    'x-content-type-options': 'nosniff',
  }
  if (!span) return new Response(null, { status: 416, headers: { ...headers, 'content-range': 'bytes */' + size } })
  const { start, end } = span
  if (range) headers['content-range'] = `bytes ${start}-${end}/${size}`
  headers['content-length'] = String(end - start + 1)
  // 把文件句柄交给可取消的流。大视频跳转位置时只传所需字节。
  let body = null
  // HEAD 和 GET 共用字节范围判定，但只有 GET 需要启动文件流。
  if (size && request.method !== 'HEAD') {
    const stream = file.createReadStream({ start, end, signal: request.signal })
    stream.once('error', error => {
      if (error.name !== 'AbortError') void trace.failure(error)
    }).once('end', () => { void trace.success(null) })
    body = Readable.toWeb(stream, { strategy: { size: chunk => chunk.byteLength } })
  }
  return new Response(body, { status: range ? 206 : 200, headers })
}

async function readMedia(request, path, trace) {
  // 非阻塞打开后核对同一个句柄。目录、设备和命名管道不能占住媒体读线程。
  const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK)
  let response
  try {
    const stat = await file.stat()
    // 未知扩展名作为字节流处理；协议响应禁止 Chromium 自行嗅探类型。
    const mime = mimeTypes.get(extname(path).toLowerCase()) ?? 'application/octet-stream'
    response = stat.isFile() ? mediaResponse(request, file, { size: stat.size, mime, trace }) : new Response(null, { status: 404 })
    return response
  } finally {
    // 无响应体时没有流接管句柄。
    if (!response?.body) await file.close()
  }
}

async function serveMedia(contents, request) {
  if (!['GET', 'HEAD'].includes(request.method)) return new Response(null, { status: 405 })
  const path = localPath(request.url)
  if (!path) return new Response(null, { status: 404 })
  const trace = operation(contents, { module: 'game_library', event: 'read_media', code: 'GAME_LIBRARY' }, true)
  try {
    const response = await readMedia(request, path, trace)
    if (response.ok && !response.body) void trace.success(null)
    return response
  } catch (error) {
    // 保留媒体元素的回退；已取消的 Chromium 读请求不是文件故障。
    if (!request.signal.aborted) void trace.failure(error)
    return new Response(null, { status: 404 })
  }
}

export function bindGameMedia(contents, page) {
  const { protocol, webRequest } = contents.session
  const filter = { urls: [gameMediaScheme + '://*/*'] }
  // 协议回调没有帧身份。在请求进入协议前只放行本窗口主文档的图片和视频。
  webRequest.onBeforeRequest(filter, (details, callback) => {
    const allowed = resourceTypes.has(details.resourceType)
      && authorizedFrame(contents, page, { sender: details.webContents, senderFrame: details.frame })
    callback({ cancel: !allowed })
  })
  protocol.handle(gameMediaScheme, request => serveMedia(contents, request))
  // 协议和请求监听器绑定在 session 上，需要在窗口销毁时显式解绑。
  contents.once('destroyed', () => {
    protocol.unhandle(gameMediaScheme)
    webRequest.onBeforeRequest(filter, null)
  })
}
