import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

export async function nativeWorkspace(t, script) {
  // 真实的 execFile 和协议仍生效；测试只替换原生程序，不读取活动目录。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-ipc-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const binary = join(root, 'ssmt4-linux')
  await writeFile(binary, '#!/bin/sh\nset -eu\n' + script, { mode: 0o700 }).catch(cause => {
    throw new Error(`无法写入临时原生助手：${binary}`, { cause })
  })
  // 应用可能是从另一个宿主运行的，必须让本次子进程只访问独占夹具。
  const override = process.env.SSMT4_HOST_BINARY
  process.env.SSMT4_HOST_BINARY = binary
  t.after(() => {
    if (override === undefined) delete process.env.SSMT4_HOST_BINARY
    else process.env.SSMT4_HOST_BINARY = override
  })
  return { root, binary }
}

export function ipcWindow() {
  const page = new URL('file:///app/index.html')
  const contents = new EventEmitter(), handlers = new Map()
  // 使用哈希路由验证授权按文档而非完整地址判定。
  contents.mainFrame = { url: page.href + '#/settings' }
  contents.ipc = { handle: (channel, handler) => handlers.set(channel, handler) }
  const event = { sender: contents, senderFrame: contents.mainFrame }
  // 所有请求都经过真实绑定后的处理器，不直接调用内部校验函数。
  const invoke = (channel, ...args) => {
    const handle = handlers.get(channel)
    assert.equal(typeof handle, 'function', `桌面 IPC 未注册处理器：${channel}`)
    return handle(event, ...args)
  }
  return { page, contents, window: { webContents: contents }, handlers, event, invoke }
}
