import test from 'node:test'
import assert from 'node:assert/strict'
import { bindLogStoragePolicy, bindOpenLogViewer } from '../../desktop/diagnostics/settings.mjs'
import { bindLogViewer } from '../../desktop/diagnostics/live-log.mjs'
import { boundedObject } from '../../shared/diagnostic-input.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { unwrap } from '../../shared/log-wire.mjs'

function bridge(page) {
  const handlers = new Map()
  // 捕获真实注册的处理器，保留 Electron 主帧比较所需的对象身份。
  // 仅捕获窗口级处理器，和生产入口一样没有进程级的回退通道。
  const contents = {
    mainFrame: { url: page.href }, isDestroyed: () => false,
    ipc: { handle: (...args) => handlers.set(...args), removeHandler: name => handlers.delete(name) },
  }
  const frame = { sender: contents, senderFrame: contents.mainFrame }
  // 缺失处理器应报出通道名，而不是在调用替身时触发 TypeError。
  function ipcHandler(channel) {
    const handler = handlers.get(channel)
    assert.ok(handler, `没有注册 IPC：${channel}`)
    return handler
  }
  return { contents, frame, handlers, ipcHandler }
}

test('主页面只能由授权主帧无参数打开全局日志查看器', async () => {
  const page = new URL('file:///checkout/index.html')
  const { contents, frame, handlers, ipcHandler } = bridge(page)
  let opened = 0
  bindOpenLogViewer(contents, page, () => { opened++ })
  const invokeViewer = ipcHandler('ssmt4:diagnostics:open-viewer')
  // 主帧的 URL 与对象身份都必须匹配。
  const subframe = { ...frame, senderFrame: { url: page.href } }
  assert.deepEqual(await invokeViewer(subframe), { ok: false })
  // 可选参数也不合法；该动作没有按游戏或日志路径打开的能力。
  for (const args of [['fixture-game'], ['/tmp'], [undefined], [{ id: 'fixture' }]]) {
    assert.deepEqual(await invokeViewer(frame, ...args), { ok: false })
  }
  // 文档标识包含查询字符串，不能借当前窗口打开查看器。
  frame.senderFrame.url = page.href + '?redirect=1'
  assert.deepEqual(await invokeViewer(frame), { ok: false })
  frame.senderFrame.url = page.href
  assert.equal(opened, 0)
  assert.deepEqual(await invokeViewer(frame), { ok: true })
  assert.equal(opened, 1)
  // 单独绑定查看器启动处理器不会增加其他权限。
  assert.deepEqual([...handlers.keys()], ['ssmt4:diagnostics:open-viewer'])
})

const policy = {
  enabled: false, maxFileMiB: 64, maxFileAgeSeconds: 7776000, maxSessionMiB: 65536,
  maxFiles: 1024, maxTotalMiB: 65536, maxDays: 365, compress: true, rawGameCapture: false,
}

function storageBridge(request) {
  const page = new URL('file:///checkout/index.html')
  const { contents, frame, handlers, ipcHandler } = bridge(page)
  const events = []
  attachDiagnostics(contents, { electron: entry => events.push(entry) })
  bindLogStoragePolicy(contents, page, { request })
  return {
    frame, contents, handlers, events,
    readPolicy: ipcHandler('ssmt4:diagnostics:storage-policy'),
    save: ipcHandler('ssmt4:diagnostics:set-storage-policy'),
  }
}

test('存储策略只向写者转发固定动作和有界字段', async () => {
  const calls = []
  const { frame, handlers, readPolicy, save } = storageBridge((...args) => { calls.push(args); return policy })
  // 读和写都不接受子帧；主帧不能选择其他动作或附加路径。
  const subframe = { ...frame, senderFrame: { url: frame.senderFrame.url } }
  assert.deepEqual(await readPolicy(subframe), { ok: false })
  assert.deepEqual(await save(subframe, policy), { ok: false })
  assert.deepEqual(await readPolicy(frame, 'logFiles'), { ok: false })
  assert.deepEqual(await save(frame, policy, '/private'), { ok: false })
  assert.deepEqual(calls, [])
  assert.deepEqual(await readPolicy(frame), { ok: true, value: policy })
  assert.deepEqual(await save(frame, policy), { ok: true, value: policy })
  assert.deepEqual(calls, [['storagePolicy', {}], ['setStoragePolicy', policy]])
  assert.deepEqual([...handlers.keys()], ['ssmt4:diagnostics:storage-policy', 'ssmt4:diagnostics:set-storage-policy'])
})

test('存储策略拒绝越界、非整数、额外字段和无大小限制的压缩', async () => {
  const excessive = Object.entries(policy).filter(([, value]) => typeof value === 'number')
    .map(([key, value]) => ({ ...policy, [key]: value + 1 }))
  // 每个数字字段独立增加一档，错误必须来自该字段自身的上限。
  // 每组使用独立额度，确保拒绝来自字段校验而不是测试发送得太快。
  for (const input of [
    ...excessive, { ...policy, maxDays: -1 }, { ...policy, maxFiles: 1.5 }, { ...policy, maxTotalMiB: '2' },
    { ...policy, maxFileMiB: 0 }, { ...policy, enabled: 0 }, { ...policy, path: '/private' }, { enabled: false }, [],
    { ...policy, rawGameCapture: 'true' },
  ]) {
    const { frame, save } = storageBridge(() => policy)
    assert.deepEqual(await save(frame, input), { ok: false })
  }
})

test('存储策略共用单个在途名额，不向导航后的页面交付回执', async () => {
  const result = Promise.withResolvers()
  const calls = []
  const { frame, contents, readPolicy, save } = storageBridge((...args) => { calls.push(args); return result.promise })
  const pending = save(frame, policy)
  assert.deepEqual(await readPolicy(frame), { ok: false })
  // 换成同地址的新文档也不能收到旧帧发起的保存结果。
  contents.mainFrame = { url: frame.senderFrame.url }
  result.resolve(policy)
  assert.deepEqual(await pending, { ok: false })
  assert.deepEqual(calls, [['setStoragePolicy', policy]])
  assert.deepEqual(await readPolicy({ ...frame, senderFrame: contents.mainFrame }), { ok: true, value: policy })
})

test('日志策略的发布警告跨写者协议和 IPC 保留诊断号，不回显底层路径', async () => {
  const errorCode = 'CONFIG_PUBLISHED_UNSYNCED'
  const { frame, save, readPolicy, events } = storageBridge(action => action === 'setStoragePolicy'
    ? unwrap({ ok: false, code: errorCode, error: '/private/log-storage.json' })
    : unwrap({ ok: true, value: policy }))
  const reply = await save(frame, policy)
  assert.equal(reply.errorCode, errorCode)
  assert.equal(reply.operationId, events[0].operationId)
  assert.match(reply.error, /已写入.*未能同步/)
  assert.doesNotMatch(reply.error, /private/)
  assert.deepEqual(await readPolicy(frame), { ok: true, value: policy })
})

test('日志策略保存保留只读拒绝与诊断号，读取不会被当成保存失败', async () => {
  const errorCode = 'CONFIG_READ_ONLY'
  const { frame, save, readPolicy, events } = storageBridge(() =>
    unwrap({ ok: false, code: errorCode, error: '/private/log-storage.json' }))
  const reply = await save(frame, policy)
  assert.equal(reply.errorCode, errorCode)
  assert.equal(reply.operationId, events[0].operationId)
  assert.match(reply.error, /只读.*未保存/)
  assert.doesNotMatch(reply.error, /private|已写入/)
  assert.notEqual(reply.ok, true)
  const reading = await readPolicy(frame)
  assert.equal(reading.errorCode, undefined)
  assert.match(reading.error, /无法读取/)
})

test('卷身份拒绝通过日志策略管道传回，不携带原路径或成功标记', async () => {
  for (const code of ['STORAGE_VOLUME_CHANGED', 'STORAGE_VOLUME_UNAVAILABLE', 'STORAGE_VOLUME_UNVERIFIED']) {
    const { frame, save } = storageBridge(() => unwrap({ ok: false, code, error: '/private/other-disk' }))
    const reply = await save(frame, policy)
    assert.equal(reply.errorCode, code)
    assert.notEqual(reply.ok, true)
    assert.doesNotMatch(reply.error, /private|已写入/)
  }
})

test('存储策略限制转发速率，不向页面泄漏异常或未知回执', async t => {
  // 固定时钟避免环境调度改变令牌恢复速度。
  t.mock.method(performance, 'now', () => 0)
  let forwarded = 0
  const { frame, readPolicy, events } = storageBridge(() => {
    forwarded++
    if (forwarded === 1) throw new Error('/private/config')
    if (forwarded === 2) return { ...policy, path: '/private/config' }
    return policy
  })
  const rejected = await readPolicy(frame)
  const malformed = await readPolicy(frame)
  assert.equal(rejected.error, `无法读取日志存储设置。 [诊断 ${events[0].operationId}]`)
  assert.equal(malformed.operationId, events[1].operationId)
  assert.notEqual(malformed.operationId, rejected.operationId)
  assert.doesNotMatch(rejected.error, /private/)
  for (let i = 0; i < 2; i++) assert.deepEqual(await readPolicy(frame), { ok: true, value: policy })
  assert.deepEqual(await readPolicy(frame), { ok: false })
  assert.equal(forwarded, 4)
})

function liveBridge(request) {
  const page = new URL('file:///checkout/electron/desktop/log-viewer/index.html')
  const { contents, frame, handlers, ipcHandler } = bridge(page)
  const calls = []
  // 单独记录收到停止的连接，才能发现控制动作被误发给旧写者。
  const stoppedWriters = []
  let observe
  const events = []
  const writer = {
    request,
    electron: entry => events.push(entry),
    onWriter(callback) {
      observe = callback
      // 未连接、重连发布、取消监听都走真实绑定使用的观察接口。
      callback(undefined)
      return () => { observe = undefined }
    },
  }
  const dispose = bindLogViewer(contents, { page, writer })
  const invokePage = ipcHandler('ssmt4:diagnostics:live-page')
  const invokeHistory = ipcHandler('ssmt4:diagnostics:history')
  return {
    invokePage, invokeHistory, frame, calls, handlers, dispose, stoppedWriters, events,
    publish(cursor, result, stopError) {
      const started = Promise.withResolvers()
      observe?.({
        request: async (action, args) => {
          calls.push([action, args])
          if (action === 'liveStart') return cursor
          if (action === 'liveStop') {
            stoppedWriters.push(cursor)
            if (stopError) throw stopError
            return null
          }
          // 通知测试请求已入队，再允许替身交付延迟回执。
          started.resolve()
          return result
        },
      })
      return started.promise
    },
  }
}

test('实时窗口先取高水位，再只用写者游标分页', async () => {
  const live = liveBridge()
  // 页面不得用事件自身的序号替代写者给的分页游标。
  const result = { events: ['2026-11-27 14:44:37.879 INFO [game.runtime] 进程已启动'], next: 91, skipped: 0 }
  // 首帧要重置旧缓存；同一连接的后续页只追加，不反复重置。
  live.publish(90, result)
  // 页面尚未请求，起点已经进入写者控制队列。
  assert.deepEqual(live.calls, [['liveStart', {}]])
  assert.equal(await live.invokePage({ ...live.frame, senderFrame: { url: live.frame.senderFrame.url } }), null)
  assert.equal(await live.invokePage(live.frame, { after: 0 }), null)
  assert.equal(await live.invokePage(live.frame, { gameId: 'fixture' }), null)
  assert.deepEqual(await live.invokePage(live.frame), { ...result, reset: true })
  assert.deepEqual(await live.invokePage(live.frame), { ...result, reset: false })
  assert.deepEqual(live.calls, [['liveStart', {}], ['livePage', { after: 90 }], ['livePage', { after: 91 }]])
  await live.dispose()
  assert.deepEqual(live.calls.at(-1), ['liveStop', {}])
  assert.deepEqual(live.stoppedWriters, [90])
})

test('实时分页故障返回诊断号，重试使用同一游标和编号', async () => {
  const live = liveBridge()
  const result = Promise.withResolvers()
  const started = live.publish(25, result.promise)
  const first = live.invokePage(live.frame)
  // 真实分页已取得起点；失败后不能重取高水位，否则会跳过错误期间的记录。
  await started
  result.reject(new Error('/private/writer'))
  const failed = await first
  const repeated = await live.invokePage(live.frame)
  assert.equal(failed.error, `logViewer.live.readFailed [诊断 ${failed.operationId}]`)
  assert.equal(repeated.operationId, failed.operationId)
  // 编号必须来自统一日志事件，不接受只在界面拼接的占位编号。
  assert.deepEqual(live.events.map(item => item.operationId), [failed.operationId])
  assert.deepEqual(live.calls, [['liveStart', {}], ['livePage', { after: 25 }], ['livePage', { after: 25 }]])
  await live.dispose()
})

test('换线和关窗丢弃尚未返回的旧记录，并解除写者订阅', async () => {
  const live = liveBridge(), first = Promise.withResolvers(), last = Promise.withResolvers()
  const firstStarted = live.publish(90, first.promise)
  const oldRead = live.invokePage(live.frame)
  // 以实际进入写者的请求作为信号，不依赖 Promise 微任务先后顺序。
  await firstStarted
  assert.equal(await live.invokePage(live.frame), null)
  // 切换连接不等旧读取完成，旧页不能推进新写者的游标。
  const lastStarted = live.publish(3, last.promise, new Error('日志通道已关闭'))
  first.resolve({ events: ['2026-11-27 14:44:37.879 INFO [core] 旧写者'], next: 99, skipped: 0 })
  assert.equal(await oldRead, null)

  const newRead = live.invokePage(live.frame)
  await lastStarted
  assert.deepEqual(live.calls, [['liveStart', {}], ['livePage', { after: 90 }], ['liveStart', {}], ['livePage', { after: 3 }]])
  const closing = live.dispose()
  // 停止动作要同步入队，不等待下一次打开，也不发送给已断开的写者。
  assert.deepEqual(live.calls.at(-1), ['liveStop', {}])
  assert.deepEqual(live.stoppedWriters, [3])
  await closing
  // 关窗后的新连接不得再向已关闭窗口提交 liveStart。
  live.publish(400, {})
  last.resolve({ events: ['2026-11-27 14:44:37.879 INFO [core] 关窗前仍未交付'], next: 4, skipped: 0 })
  assert.equal(await newRead, null)
  assert.equal(live.calls.length, 5)
  assert.equal(live.handlers.size, 0)
})

test('没有写者时关窗不发停止动作', async () => {
  const live = liveBridge()
  await live.dispose()
  // 注销后即使写者才上线，也不能为已关闭窗口初始化分页。
  live.publish(4, {})
  assert.deepEqual(live.calls, [])
  assert.equal(live.handlers.size, 0)
})

test('历史 IPC 只从查看器主帧列出日志或按规范文件名读取', async () => {
  const stem = '2026-11-27-[5b6f4bd9-ea9f-4cc9-bd64-aa0180179544]'
  // 校验轮转序号的两端和压缩后缀，文件列表不是任意路径协议。
  const name = `${stem}.log`
  const names = [name, `${stem}.log.gz`, `${stem}-0000000001.log`, `${stem}-4294967295.log.gz`]
  const lines = ['2026-11-27 14:44:37.879 INFO [core] 已保存']
  const requests = []
  const live = liveBridge((action, args) => {
    requests.push([action, args])
    return action === 'logFiles' ? names : lines
  })
  const { invokeHistory, frame } = live
  // 规范文件名必须由宿主解析；替身会核对客户端不能附加路径或偏移。
  const subframe = { ...frame, senderFrame: { url: frame.senderFrame.url } }
  assert.deepEqual(await invokeHistory(subframe, 'logFiles'), { ok: false })
  for (const args of [
    ['logFiles', {}], ['logFile'], ['logFile', name, 0], ['logFile', '../' + name],
    ['logFile', name + '\n'], ['logFile', name.replace('[', '').replace(']', '')],
    ['logFile', `${stem}-0000000000.log`], ['logFile', `${stem}-4294967296.log.gz`],
    ['logFile', `${stem}-1.log`], ['logFile', `${name}.zip`],
    ['logFile', 'x'.repeat(65536)], ['catalog'], ['config'], ['livePage', { after: 0 }],
  ]) {
    assert.deepEqual(await invokeHistory(frame, ...args), { ok: false })
  }
  assert.deepEqual(await invokeHistory(frame, 'logFiles'), { ok: true, value: names })
  for (const name of names) assert.deepEqual(await invokeHistory(frame, 'logFile', name), { ok: true, value: lines })
  assert.deepEqual(requests, [['logFiles', {}], ...names.map(name => ['logFile', { name }])])
  await live.dispose()
})

test('历史每次只读取一次，丢弃不再授权的回执并隐藏底层错误', async () => {
  const result = Promise.withResolvers()
  const live = liveBridge(() => result.promise)
  const original = live.frame.senderFrame.url
  const pending = live.invokeHistory(live.frame, 'logFiles')
  // 并发拒绝和之后的导航分别覆盖读取边界的两次授权。
  assert.deepEqual(await live.invokeHistory(live.frame, 'logFiles'), { ok: false })
  live.frame.senderFrame.url = original + '?redirect=1'
  result.resolve(['不应交付的文件'])
  assert.deepEqual(await pending, { ok: false })
  await live.dispose()

  // 不同的底层读取错误以同一个固定状态返回，页面不能收到本机路径。
  const failed = liveBridge(() => { throw new Error('/private/logs/path') })
  const reply = await failed.invokeHistory(failed.frame, 'logFiles')
  assert.equal(reply.error, `logViewer.history.readFailed [诊断 ${failed.events[0].operationId}]`)
  assert.equal(reply.operationId, failed.events[0].operationId)
  await failed.dispose()
})

test('诊断参数拒绝深层、超大、稀疏数组和原型属性', () => {
  assert.equal(boundedObject({nested:[{value:'short'}]}),true)
  // 循环会耗尽深度预算，稀疏数组要按展开长度拒绝，而不是只数可枚举键。
  const cycle = {}; cycle.self = cycle
  // JSON 构造自有的 __proto__ 键；对象字面量会改变原型而不是产生同一个输入。
  for (const item of [cycle,{tags:new Array(1e7)},{name:'x'.repeat(20000)},JSON.parse('{"__proto__":{"depth":1}}')]) {
    assert.equal(boundedObject(item),false)
  }
})

