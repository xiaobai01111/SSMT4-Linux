import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { pathToFileURL } from 'node:url'
import { bindGameMedia, gameMediaScheme } from '../../../electron/ipc/library/bindings.mjs'
import { mediaSource } from '../../../src/features/games/info.ts'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

function fixture() {
  // 使用开发入口与实际 Hash 路由，覆盖 HTTP 文档的授权判断。
  const page = new URL('http://127.0.0.1:3000/')
  const contents = { mainFrame: { url: page.href + '#/games' } }
  // 捕获同一 session 中的请求授权和协议回调，分别覆盖窗口与文件读取约定。
  const handlers = {}
  contents.session = {
    protocol: {
      handle: (scheme, serve) => { handlers.scheme = scheme; handlers.serve = serve },
      unhandle: scheme => { handlers.removed = scheme },
    },
    webRequest: {
      onBeforeRequest: (filter, authorize) => { handlers.filter = filter; handlers.authorize = authorize },
    },
  }
  contents.once = (name, dispose) => { handlers.event = name; handlers.dispose = dispose }
  bindGameMedia(contents, page)
  return { contents, handlers }
}

test('桌面开发入口与静态入口使用同一个媒体协议', () => {
  const path = '/tmp/图片 #%.png'
  const urls = [path, pathToFileURL(path).href]
  globalThis.window = { location: new URL('http://127.0.0.1:3000/'), ssmt4Desktop: {} }
  try {
    // 文件网址和文件选择器给出的绝对路径必须得到同一份原文件。
    const source = new URL(mediaSource(urls[0]))
    assert.equal(source.protocol, gameMediaScheme + ':')
    assert.equal(source.searchParams.get('path'), path)
    assert.equal(mediaSource(urls[1]), source.href)
    // 静态入口沿用同一个地址，浏览器预览仍可使用普通媒体网址。
    window.location = new URL('file:///app/index.html')
    assert.equal(mediaSource(path), source.href)
    assert.equal(mediaSource('file://other-host/share/a.png'), undefined)
    delete window.ssmt4Desktop
    assert.equal(mediaSource(path), undefined)
    assert.equal(mediaSource('https://example.test/a.png'), 'https://example.test/a.png')
  } finally { delete globalThis.window }
})

test('只有当前窗口的主文档可发起图片和视频请求', () => {
  const { contents, handlers } = fixture()
  let result
  const details = { webContents: contents, frame: contents.mainFrame, resourceType: 'image' }
  const authorize = event => handlers.authorize(event, reply => { result = reply.cancel })
  assert.deepEqual(handlers.filter.urls, [gameMediaScheme + '://*/*'])
  for (const allowed of [details, { ...details, resourceType: 'media' }]) {
    authorize(allowed)
    assert.equal(result, false)
  }
  // 另一窗口、同地址子帧和导航请求均不能向协议读取本机字节。
  for (const rejected of [{ webContents: {} }, { frame: { ...contents.mainFrame } }, { resourceType: 'mainFrame' }, { resourceType: 'xhr' }]) {
    authorize({ ...details, ...rejected })
    assert.equal(result, true)
  }
  contents.mainFrame.url = 'http://127.0.0.1:3000/other'
  authorize(details)
  assert.equal(result, true)
  // 窗口生命周期结束后清理 session 绑定。
  assert.equal(handlers.event, 'destroyed')
  handlers.dispose()
  assert.equal(handlers.removed, handlers.scheme)
  assert.equal(handlers.authorize, null)
})

test('媒体响应传输指定区间并处理失效路径', async () => {
  const { contents, handlers } = fixture()
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  const directory = await mkdtemp(join(tmpdir(), 'ssmt4-media-'))
  const address = path => gameMediaScheme + '://local/?path=' + encodeURIComponent(path)
  const image = join(directory, '测试 #%.png')
  try {
    // 只验证传输的原始字节，图片解码由 Chromium 测试覆盖。
    await writeFile(image, '0123456789')
    const respond = (path, init) => handlers.serve(new Request(address(path), init))
    const response = await respond(image, { headers: { Range: 'bytes=2-5' } })
    // 流应返回原文件中准确的连续字节，并告知播放器完整文件长度。
    assert.equal(response.status, 206)
    assert.equal(response.headers.get('content-range'), 'bytes 2-5/10')
    assert.equal(response.headers.get('content-type'), 'image/png')
    assert.equal(await response.text(), '2345')
    // Chromium 可以从文件末尾取字节，也可能因文件变小请求越界。
    const suffix = await respond(image, { headers: { Range: 'bytes=-2' } })
    assert.equal(await suffix.text(), '89')
    const invalid = await respond(image, { headers: { Range: 'bytes=10-' } })
    assert.equal(invalid.status, 416)
    assert.equal(invalid.headers.get('content-range'), 'bytes */10')
    assert.equal((await respond(image, { method: 'HEAD' })).body, null)
    assert.equal((await respond(image, { method: 'POST' })).status, 405)
    // 目录、缺失文件以及相对地址只产生空错误响应。
    assert.equal((await respond(directory)).status, 404)
    assert.equal((await respond(image + '.missing')).status, 404)
    assert.equal((await respond('relative.png')).status, 404)
    assert.equal(logs.length, 1)
    assert.equal(logs[0].event, 'read_media')
    assert.match(logs[0].cause, /ENOENT/)
  } finally {
    // 流消费完毕后再删除夹具，测试间没有共享文件路径。
    await rm(directory, { recursive: true })
  }
})

test('真实宿主按播放器背压传送二进制，取消读取和跳转不产生介质故障', async t => {
  const { contents, handlers } = fixture()
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  const directory = await mkdtemp(join(tmpdir(), 'ssmt4-stream-'))
  t.after(() => rm(directory, { recursive: true }))
  const path = join(directory, 'clip.MP4')
  // 使用远大于管道容量的文件。正文含换行和无效 UTF-8，不能重新当作首帧解析。
  const bytes = Buffer.alloc(2 * 1024 * 1024, Buffer.from([0, 255, 10, 13]))
  await writeFile(path, bytes)
  const url = gameMediaScheme + '://local/?path=' + encodeURIComponent(path)
  const request = init => handlers.serve(new Request(url, init))
  const headers = { Range: 'bytes=10-99999999' }
  const head = await request({ method: 'HEAD', headers })
  assert.equal(head.status, 206)
  const metadata = Object.fromEntries(head.headers)
  assert.equal(metadata['content-type'], 'video/mp4')
  assert.equal(metadata['content-length'], String(bytes.length - 10))
  assert.equal(metadata['cache-control'], 'no-store')
  assert.equal(metadata['x-content-type-options'], 'nosniff')
  assert.equal(head.body, null)
  const streamed = await request({ headers })
  assert.deepEqual(Buffer.from(await streamed.arrayBuffer()), bytes.subarray(10))
  // 读者主动取消和 Request.signal 触发中止分别走两条路径。
  const reader = (await request()).body.getReader()
  const first = await reader.read()
  assert.ok(first.value.length < bytes.length)
  await reader.cancel()
  const controller = new AbortController()
  const response = await request({ signal: controller.signal })
  controller.abort()
  await assert.rejects(response.arrayBuffer(), { name: 'AbortError' })
  assert.equal((await request({ signal: controller.signal })).status, 404)
  assert.deepEqual(logs, [])
})
