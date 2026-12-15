import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { downloadCenter } from '../../../electron/ipc/downloads/download-center.mjs'

// 只替换 Electron 的注册面；安全检查、操作转换和 Unix 套接字均使用产品路径。
export function windowFor(client) {
  const page = new URL('file:///app/index.html')
  const contents = new EventEmitter()
  contents.mainFrame = { url: page.href + '#/downloads' }
  // 同一窗口可注册多套白名单，调用测试显式选择进入哪个通道。
  const handlers = new Map()
  contents.ipc = { handle(name, handler) { handlers.set(name, handler) } }
  client.bind(contents, page)
  assert.deepEqual([...handlers.keys()].sort(), ['ssmt4:cache', 'ssmt4:downloads', 'ssmt4:game-verification'])
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const invoke = handlers.get('ssmt4:downloads'), cache = handlers.get('ssmt4:cache')
  const verify = handlers.get('ssmt4:game-verification')
  return { contents, event, invoke, cache, verify, call: (...args) => invoke(event, ...args) }
}

function setEnv(key, value) {
  if (value === undefined) delete process.env[key]
  else process.env[key] = value
}

// 任何一次越权启动备用助手都会留下可核对的标记。
const helper = `#!/bin/sh
set -eu
printf '%s\\n' "$@" >> launches
printf '{"socket":"%s/rpc.sock"}\\n' "$PWD"
cat >/dev/null
printf 'closed\\n' >> launches
`

export async function fixture(t, { direct = false, reply } = {}) {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-downloads-'))
  const socket = join(root, 'rpc.sock')
  const binary = join(root, 'helper')
  // 覆盖仅限当前测试进程；绝不向启动测试时可能继承的用户宿主发请求。
  const inherited = process.env.SSMT4_DOWNLOAD_SOCKET
  const original = process.env.SSMT4_HOST_BINARY
  const requests = []
  let client, server
  t.after(async () => {
    // 助手可能仍读管道或持有目录，删除临时文件必须在子进程退出之后。
    await client?.shutdown()
    if (server?.listening) await new Promise(resolve => server.close(resolve))
    setEnv('SSMT4_HOST_BINARY', original)
    setEnv('SSMT4_DOWNLOAD_SOCKET', inherited)
    await rm(root, { force: true, recursive: true })
  })
  await writeFile(binary, helper, { mode: 0o700 }).catch(cause => {
    throw new Error('无法创建下载中心测试助手', { cause })
  })
  setEnv('SSMT4_HOST_BINARY', binary)
  setEnv('SSMT4_DOWNLOAD_SOCKET', direct ? undefined : socket)
  if (reply) {
    // 测试端只在观察连接送完请求后回包，可以精确安排某一问中断。
    server = createServer({ allowHalfOpen: true }, stream => {
      let line = ''
      stream.setEncoding('utf8').on('data', chunk => { line += chunk })
      stream.on('end', () => {
        assert.equal(line.indexOf('\n'), line.length - 1)
        const envelope = JSON.parse(line)
        assert.ok(['cache', 'downloads', 'game-verification'].includes(envelope.window))
        requests.push(envelope.request)
        reply(stream, envelope.request, envelope)
      })
    })
    await new Promise((resolve, reject) => server.once('error', reject).listen(socket, resolve))
  }
  // 只有监听端已可用才创建应用级客户端，套接字不存在的用例故意跳过监听。
  client = downloadCenter(true)
  return { client, requests, launches: () => readFile(join(root, 'launches'), 'utf8') }
}

export const respond = (stream, value) => stream.end(JSON.stringify({ value }) + '\n')
