import test from 'node:test'
import assert from 'node:assert/strict'
import { bindLogStoragePolicy } from '../../../electron/ipc/diagnostics/settings.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { unwrap } from '../../../electron/transport/log/log-wire.mjs'
import { ipcWindow } from '../fixtures/coverage-ipc.mjs'

// 按现有上限构造合法快照，逐项加一可覆盖每个配额是否被桥提前拦截。
const policy = {
  enabled: false, maxFileMiB: 64, maxFileAgeSeconds: 7776000, maxSessionMiB: 65536,
  maxFiles: 1024, maxTotalMiB: 65536, maxDays: 365, compress: true, rawGameCapture: false,
}

function storageBridge(request) {
  const { contents, event: frame, handlers, page } = ipcWindow()
  contents.isDestroyed = () => false
  // 保留真实通道的事件参数，测试会用旧文档或同址子帧再提交一次。
  const ipcHandler = name => handlers.get('ssmt4:diagnostics:' + name)
  // 只替换写者端点，同时核实 IPC 交付的编号能关联实际诊断。
  const events = []
  attachDiagnostics(contents, { electron: entry => events.push(entry) })
  bindLogStoragePolicy(contents, page, { request })
  return {
    frame, contents, handlers, events,
    readPolicy: ipcHandler('storage-policy'),
    save: ipcHandler('set-storage-policy'),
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

test('存储策略只拦截传输类型错误和额外字段', async () => {
  // 非整数、损失精度的整数和额外字段都无法按约定无损往返。
  for (const input of [
    { ...policy, maxDays: -1 }, { ...policy, maxFiles: 1.5 }, { ...policy, maxTotalMiB: '2' },
    { ...policy, maxFiles: Number.MAX_SAFE_INTEGER + 1 }, { ...policy, maxFiles: NaN },
    { ...policy, enabled: 0 }, { ...policy, path: '/private' }, { enabled: false }, [], { ...policy, rawGameCapture: 'true' },
  ]) {
    let called = false
    const { frame, save } = storageBridge(() => { called = true })
    assert.deepEqual(await save(frame, input), { ok: false })
    assert.equal(called, false)
  }
})

test('压缩与配额组合由写者决定，同一形状的请求只转发一次', async () => {
  const excessive = Object.entries(policy).filter(([, value]) => typeof value === 'number')
    .map(([key, value]) => ({ ...policy, [key]: value + 1 }))
  // 所有边界样例逐个交由写者拒绝，验证 IPC 不能因旧版上限而跳过写者。
  for (const input of [...excessive, { ...policy, maxFileMiB: 0 }]) {
    const calls = []
    const { frame, save, events } = storageBridge((...args) => {
      calls.push(args)
      return unwrap({ ok: false, code: 'INVALID', error: '/private/config' })
    })
    const reply = await save(frame, input)
    assert.deepEqual(calls, [['setStoragePolicy', input]])
    assert.deepEqual(reply, { error: 'LOG_STORAGE_POLICY', errorCode: 'INVALID', operationId: events[0].operationId })
  }
  // 若新写者扩大范围，旧桥也应允许读取和保存该快照。
  const expanded = { ...policy, maxDays: 366 }
  const { frame, save } = storageBridge(() => expanded)
  assert.deepEqual(await save(frame, expanded), { ok: true, value: expanded })
})

test('表单只转发固定读取动作，校验写者返回的范围形状并隔离保存参数', async () => {
  // 表单只允许声明数值配额和压缩要求，不包含配置路径等内部字段。
  const limits = Object.fromEntries(Object.entries(policy).filter(([, value]) => typeof value === 'number'))
  const form = { policy, limits, minCompressedFileMiB: 1 }
  const calls = []
  const { frame, readPolicy, save } = storageBridge((...args) => {
    calls.push(args)
    return calls.length === 1 ? form : { ...form, limits: { ...limits, path: '/private' } }
  })
  assert.deepEqual(await readPolicy(frame, 'form'), { ok: true, value: form })
  // 读取时才有的约束不能被页面作为参数送回写者。
  assert.deepEqual(await save(frame, form), { ok: false })
  assert.deepEqual(await readPolicy(frame, 'form', 'etc'), { ok: false })
  const reply = await readPolicy(frame, 'form')
  assert.equal(reply.error, 'LOG_STORAGE_POLICY')
  assert.deepEqual(calls, [['storagePolicyForm', {}], ['storagePolicyForm', {}]])
})

test('存储策略共用单个在途名额，不向导航后的页面交付回执', async () => {
  const result = Promise.withResolvers()
  const calls = []
  const { frame, contents, readPolicy, save } = storageBridge((...args) => { calls.push(args); return result.promise })
  // 单个在途名额由读取和保存共用，不能在尚未确定落盘时读旧值。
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
  // 走真实解码器，模拟已发布但目录未同步的写者回执。
  const errorCode = 'CONFIG_PUBLISHED_UNSYNCED'
  const { frame, save, readPolicy, events } = storageBridge(action => action === 'setStoragePolicy'
    ? unwrap({ ok: false, code: errorCode, error: '/private/log-storage.json' })
    : unwrap({ ok: true, value: policy }))
  const reply = await save(frame, policy)
  assert.equal(reply.errorCode, errorCode)
  assert.equal(reply.operationId, events[0].operationId)
  assert.equal(reply.error, 'LOG_STORAGE_POLICY')
  assert.doesNotMatch(reply.error, /private/)
  assert.deepEqual(await readPolicy(frame), { ok: true, value: policy })
})

test('日志策略保存保留只读拒绝与诊断号，读取和保存都仅转发结构化状态', async () => {
  const errorCode = 'CONFIG_READ_ONLY'
  const { frame, save, readPolicy, events } = storageBridge(() =>
    unwrap({ ok: false, code: errorCode, error: '/private/log-storage.json' }))
  const reply = await save(frame, policy)
  assert.equal(reply.errorCode, errorCode)
  assert.equal(reply.operationId, events[0].operationId)
  assert.equal(reply.error, 'LOG_STORAGE_POLICY')
  assert.doesNotMatch(reply.error, /private|已写入/)
  assert.notEqual(reply.ok, true)
  // 读取失败也要保留原生代码，选择哪条提示由页面决定。
  const reading = await readPolicy(frame)
  assert.equal(reading.errorCode, errorCode)
  assert.equal(reading.error, 'LOG_STORAGE_POLICY')
})

test('卷身份拒绝通过日志策略管道传回，不携带原路径或成功标记', async () => {
  // 卷不可用、身份改变和身份未知需要不同的恢复提示，不能合并成通用失败。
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
  // 异常抛出与坏回执属于不同技术原因，同一故障轮询不能吞掉后者。
  const rejected = await readPolicy(frame)
  const malformed = await readPolicy(frame)
  assert.equal(rejected.error, 'LOG_STORAGE_POLICY')
  assert.equal(rejected.operationId, events[0].operationId)
  assert.equal(malformed.operationId, events[1].operationId)
  assert.notEqual(malformed.operationId, rejected.operationId)
  assert.doesNotMatch(rejected.error, /private/)
  for (let i = 0; i < 2; i++) assert.deepEqual(await readPolicy(frame), { ok: true, value: policy })
  assert.deepEqual(await readPolicy(frame), { ok: false })
  assert.equal(forwarded, 4)
})
