import assert from 'node:assert/strict'
import test from 'node:test'
import { sameDocument } from '../../../electron/ipc/frame.mjs'
import { bindLogging, validateEntry } from '../../../electron/ipc/diagnostics/bindings.mjs'

const entry = {
  level: 'ERROR', module: 'download', event: 'repair', message: '修复失败',
  cause: '暂存文件丢失', code: 'TASK_REPAIR', file: 'src/repair.ts', line: 128, taskId: '23', durationMs: 0,
}

test('主进程只接受有界的前端日志字段', () => {
  assert.equal(validateEntry(entry), true)
  // Nuxt 构造的可选字段可以是 undefined，序列化后会自然省略。
  assert.equal(validateEntry({ ...entry, stack: undefined }), true)
  const inherited = Object.create(entry)
  // 时间、来源和会话均来自宿主。拒绝未知字段和 JSON 无法无损表示的数字。
  const invalid = [
    null, inherited, Object.assign([], entry),
    { ...entry, source: '[Rust-console]' }, { ...entry, sessionId: '123-456-0' }, { ...entry, timestamp: '2026-11-21' },
    { ...entry, level: 'OFF' }, { ...entry, target: 'core.security' }, { ...entry, level: 'error' }, { ...entry, module: '' },
    { ...entry, event: undefined }, { ...entry, message: '   ' }, { ...entry, cause: {} },
    { ...entry, line: Infinity }, { ...entry, line: 1.5 }, { ...entry, line: 0 },
    { ...entry, durationMs: NaN }, { ...entry, durationMs: -1 }, { ...entry, durationMs: 10 ** 16 },
    { ...entry, stack: 'x'.repeat(16385) },
  ]
  for (const item of invalid) assert.equal(validateEntry(item), false)
})

test('批准的文档容许 Hash 路由，拒绝其他文件和服务器', () => {
  const source = new URL('http://127.0.0.1:3210/')
  const file = new URL('file:///tmp/fixture/index.html')
  assert.equal(sameDocument(`${source}#/about`, source), true)
  assert.equal(sameDocument(`${file}#/about`, file), true)
  // file URL 的 origin 都是 null，因此完整路径也必须匹配。
  assert.equal(sameDocument('file:///tmp/fixture/other.html', file), false)
  assert.equal(sameDocument('https://127.0.0.1:3210/', source), false)
  assert.equal(sameDocument('http://127.0.0.1:3211/', source), false)
  // Hash 是应用路由，query 属于原始文档地址的一部分。
  assert.equal(sameDocument('http://127.0.0.1:3210/?other', source), false)
  assert.equal(sameDocument('无效地址', source), false)
})

function fakeContents(page, logger) {
  let handler
  // 复用主进程绑定实现，替身仅提供可捕获当前帧和 IPC handler 的窗口接口。
  const contents = {
    getOSProcessId: () => 144,
    mainFrame: { url: page.href },
    ipc: { handle(name, callback) { assert.equal(name, 'ssmt4:logging:write'); handler = callback } },
  }
  bindLogging(contents, page, logger)
  return { contents, handler }
}

test('日志调用必须来自该窗口的当前主帧', async () => {
  const page = new URL('file:///tmp/fixture/index.html')
  const accepted = []
  const logger = {
    send: data => {
      if (data.level === 'DEBUG') return
      accepted.push(data)
      return Promise.resolve()
    },
  }
  const { contents, handler } = fakeContents(page, logger)
  const valid = { sender: contents, senderFrame: contents.mainFrame }
  assert.equal(await handler(valid, entry), 'ok')
  // 宿主过滤关闭的级别也返回成功，preload 不会因缺少写入触发后备诊断。
  assert.equal(await handler(valid, { ...entry, level: 'DEBUG' }), 'ok')
  // 具有相同 URL 的子帧和已被替换的旧主帧不拥有窗口的写入权限。
  assert.equal(await handler({ ...valid, sender: {} }, entry), 'unauthorized')
  assert.equal(await handler({ ...valid, senderFrame: { url: page.href } }, entry), 'unauthorized')
  assert.equal(await handler({ ...valid, senderFrame: null }, entry), 'unauthorized')
  assert.equal(await handler(valid, { ...entry, level: 'INFO' }), 'ok')
  contents.mainFrame.url = 'file:///tmp/fixture/unapproved.html'
  assert.equal(await handler(valid, entry), 'unauthorized')
  assert.deepEqual(accepted, [{ ...entry, processId:144 }, { ...entry, level: 'INFO', processId:144 }])
})

test('传输失败只通过 Electron IPC 暴露静态诊断', async () => {
  const page = new URL('file:///tmp/fixture/index.html')
  const logger = { send: async () => { throw new Error('k=PrivateCredential') } }
  const { contents, handler } = fakeContents(page, logger)
  // 失败通过成功解析的固定状态传回，不触发 Electron 默认的异常打印。
  const status = await handler({ sender: contents, senderFrame: contents.mainFrame }, entry)
  assert.equal(status, 'unavailable')
})

test('页面批量入口不允许选择外部来源或提交外部封套', async () => {
  const page = new URL('file:///tmp/fixture/index.html')
  const seen = []
  const logger = { request(action, args) {
    seen.push([action, args])
    return { accepted: args.events.length, dropped: 0 }
  } }
  const { contents, handler } = fakeContents(page, logger)
  const valid = { sender: contents, senderFrame: contents.mainFrame }
  // 即使来源是批准的主帧，外部命名空间仍只由游戏助手的 fd 3 选择。
  assert.equal(await handler(valid, { v: 2, action: 'externalBatch', args: { events: [entry] } }), 'invalid')
  assert.equal(await handler(valid, [entry, { ...entry, source: 'external' }]), 'invalid')
  assert.deepEqual(await handler(valid, [entry]), { accepted: 1, dropped: 0 })
  assert.deepEqual(seen, [['batch', { events: [{ ...entry, processId: 144 }] }]])
})
