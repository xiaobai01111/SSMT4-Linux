import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'
import { setImmediate as turn } from 'node:timers/promises'
import type { CacheAutomaticStatus, CacheCapacity, CacheCleanupStatus, ScanPhase } from '../../../src/features/storage/cache.ts'
import { reply, windowStore, type CacheResult, type CacheStub } from './cacheStore.ts'

// 两种扫描使用不同编号，另一个编号代表宿主已淘汰的后台结果。
const backgroundId = '1-2-1', manualId = '1-2-2', expiredId = '1-2-3'
const idle: CacheAutomaticStatus = { enabled: true, phase: 'idle', operationId: null, scanId: null, cleanId: null, triggers: [], issue: null }
const complete = (id: string): CacheAutomaticStatus => ({ ...idle, phase: 'complete', scanId: id, triggers: ['game_install'] })
const status = (operationId: string, phase: ScanPhase = 'complete') => reply({ operationId, phase, processed: 0, issueCount: 0, issues: [] })
// 真实协议将容量保留为十进制文本，局部盘点报告的超额只基于已计量范围。
const capacity: CacheCapacity = { limit: '0', over: '8192', protected: '8192', reasons: ['InUse', 'Partial'] }

function observe(t: TestContext, bridge: CacheStub) {
  // 用受控触发证明隐藏页面和禁用策略都没有续订定时器，无须等待实际秒数。
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const fixture = windowStore(t, bridge)
  t.after(() => fixture.store.setCachePageVisible(false))
  fixture.store.setCachePageVisible(true)
  return fixture
}

async function next(t: TestContext) {
  // 等待响应微任务全部处理，让下一次虚拟时间推进只释放一轮查询。
  t.mock.timers.tick(1000)
  await turn()
}

test('关闭自动策略只读一次状态，空闲时仍然没有扫描结果', async t => {
  const requested: string[] = []
  const { store } = observe(t, {
    autoStatus() { requested.push('autoStatus'); return reply({ ...idle, enabled: false }) },
    scan() { requested.push('scan'); return reply({ operationId: manualId }) },
  })
  await turn()
  // 跳过若干轮查询间隔，排除仅推迟而没有停用轮询的实现。
  t.mock.timers.tick(10000)
  await turn()
  assert.equal(store.phase, 'unscanned')
  assert.equal(store.summary, undefined)
  assert.equal(store.automatic?.enabled, false)
  assert.deepEqual(requested, ['autoStatus'])
})

test('后台真实完成时按回执读取局部快照，隐藏后停止查询', async t => {
  let current = idle
  const requested: (string | [string, string, number?])[] = []
  const { store } = observe(t, {
    autoStatus() { requested.push('autoStatus'); return reply(current) },
    status(id) { requested.push(['status', id]); return status(id, 'partial') },
    summary(id) { requested.push(['summary', id]); return reply({ capacity }) },
    page(id, offset) { requested.push(['page', id, offset]); return reply({ items: [], next: null }) },
    scan() { requested.push('scan'); return reply({ operationId: manualId }) },
  })
  await turn()
  current = { ...idle, phase: 'scanning', triggers: ['game_install'] }
  await next(t)
  // 后台正在处理时没有容量数据，维护页保留未扫展示。
  assert.equal(store.phase, 'unscanned')
  current = complete(backgroundId)
  await next(t)
  // 后台操作可完成，快照本身仍然有未能读取的地方。
  assert.equal(store.phase, 'partial')
  assert.equal(store.scanId, backgroundId)
  assert.deepEqual(store.summary?.capacity, capacity)
  // 相同完成回执可持续出现，但不重复读概要或发起新的扫描。
  await next(t)
  store.setCachePageVisible(false)
  await next(t)
  assert.deepEqual(requested, ['autoStatus', 'autoStatus', 'autoStatus', ['status', backgroundId],
    ['summary', backgroundId], ['page', backgroundId, 0], 'autoStatus'])
})

test('迟到的后台快照和过期扫描号不会覆盖更近的手动结果', async t => {
  const delayed = Promise.withResolvers<CacheResult<'summary'>>()
  let current = complete(backgroundId)
  const followed: string[] = []
  const { store } = observe(t, {
    autoStatus: () => reply(current),
    scan: () => reply({ operationId: manualId }),
    status(id) {
      followed.push(id)
      return id === expiredId ? { error: 'expired cache snapshot', errorCode: 'CACHE_SCAN_EXPIRED' } : status(id)
    },
    // 让旧后台概要晚于人工请求返回，模拟已发出的 IPC 无法撤回。
    summary: id => id === backgroundId ? delayed.promise : reply({ capacity, items: 8 }),
    page: () => reply({ items: [], next: null }),
  })
  await turn()
  await store.scan()
  assert.equal(store.scanId, manualId)
  // 先观察旧响应与手动操作的乱序抵达，再请求另一个已过期的扫描号。
  delayed.resolve(reply({ capacity, items: 1 }))
  await turn()
  await next(t)
  current = complete(expiredId)
  await next(t)
  await next(t)
  // 即使原生已丢弃后台扫描号，既有展示和提示仍对应用户刚完成的盘点。
  assert.equal(store.scanId, manualId)
  assert.equal(store.summary?.items, 8)
  assert.equal(store.phase, 'complete')
  assert.equal(store.readFailure, undefined)
  assert.equal(store.automaticFailure, '')
  assert.deepEqual(followed, [backgroundId, manualId, expiredId])
})

test('后台快照查询保留结构化故障编号，不把失败当成盘点，也不在下一轮吞掉提示', async t => {
  const operationId = '1a785a01-0123-4abc-8def-000000000001'
  let reads = 0, unavailable = true
  // 外层轮询始终正常返回同一轮次，只让读取该轮扫描的内层请求失败。
  const { store, diagnostics, notices } = observe(t, {
    autoStatus: () => reply(complete(backgroundId)),
    status(id) { reads++; return unavailable ? { error: '缓存服务无响应', operationId } : status(id) },
    summary: () => reply({ capacity }), page: () => reply({ items: [], next: null }),
  })
  await turn()
  assert.equal(store.automaticFailure, `无法读取后台缓存状态。 [诊断 ${operationId}]`)
  // 下一轮外层查询成功也不能证明此前的快照读取已经恢复。
  await next(t)
  assert.ok(store.automaticFailure.includes(operationId))
  assert.equal(store.phase, 'unscanned')
  assert.equal(reads, 1)
  assert.deepEqual(diagnostics, [], '宿主已记录，不生成第二个诊断号')
  // 浮层重试只续读同一个快照，不生成新盘点或第二条故障诊断。
  unavailable = false
  await store.retryAutomaticStatus()
  assert.equal(store.automaticFailure, '')
  assert.equal(store.scanId, backgroundId)
  assert.equal(reads, 2)
  assert.deepEqual(notices, [['success', '临时文件清理', '后台缓存检查完成']])
})

test('隐藏页面撤销进行中的状态回执和任何后续读取', async t => {
  const delayed = Promise.withResolvers<CacheResult<'autoStatus'>>()
  const calls: string[] = []
  const { store } = observe(t, {
    autoStatus() { calls.push('autoStatus'); return delayed.promise },
    status(id) { calls.push(id); return status(id) },
  })
  // 隐藏发生在原生状态已请求但没有回执时，旧观察者不可再读回列表。
  store.setCachePageVisible(false)
  delayed.resolve(reply(complete(backgroundId)))
  await turn()
  await next(t)
  assert.equal(store.phase, 'unscanned')
  assert.equal(store.automatic, undefined)
  assert.deepEqual(calls, ['autoStatus'])
})

test('关闭页面后抵达的扫描阶段回执不可追加概要或分页查询', async t => {
  const delayed = Promise.withResolvers<CacheResult<'status'>>()
  const calls: [string, string][] = []
  const { store } = observe(t, {
    autoStatus: () => reply(complete(backgroundId)),
    status(id) { calls.push(['status', id]); return delayed.promise },
    summary(id) { calls.push(['summary', id]); return reply({ capacity }) },
    page(id) { calls.push(['page', id]); return reply({ items: [], next: null }) },
  })
  await turn()
  assert.deepEqual(calls, [['status', backgroundId]])
  // 第一次状态查询已返回；关闭时卡住的是追踪该扫描号的那次请求。
  store.setCachePageVisible(false)
  delayed.resolve(status(backgroundId))
  await turn()
  await next(t)
  assert.equal(store.scanId, null)
  assert.deepEqual(calls, [['status', backgroundId]])
})

test('后台批次有独立的执行进度，并在终态保留手动清理回执', async t => {
  const manualClean = '1-2-4', automaticClean = '1-2-5', rescanned = '1-2-6'
  const active: CacheAutomaticStatus = { ...idle, operationId: automaticClean, cleanId: automaticClean, phase: 'cleaning' }
  const requested: string[] = []
  let current: CacheAutomaticStatus = { ...complete(backgroundId), operationId: automaticClean }
  let report: Partial<CacheCleanupStatus> = { operationId: automaticClean, phase: 'cleaning', processed: 1, failed: 0, issues: [] }
  const { store, notices } = observe(t, {
    autoStatus: () => reply(current), scan: () => reply({ operationId: manualId }),
    status, summary: () => reply({ safeItems: 1 }), page: () => reply({ items: [], next: null }),
    cleanSafe: () => reply({ operationId: manualClean }),
    // 两套进度共用宿主接口，按批次号返回回执，不依赖请求先后顺序。
    cleanStatus(id) {
      requested.push(id)
      return reply(id === manualClean ? { operationId: id, phase: 'complete', failed: 0, issues: [], rescanId: null } : report)
    },
  })
  await turn()
  // 单纯的后台检查已经有轮次号，仍不应当作清理批次查询。
  assert.deepEqual(requested, [])
  await store.scan()
  await store.cleanSafe()
  // 后台状态换成真实批次后才有滚动进度；之前的人工执行号继续独立存在。
  current = active
  await next(t)
  assert.equal(store.automaticCleanup?.processed, 1)
  report = { ...report, phase: 'complete', processed: 2, rescanId: rescanned }
  current = { ...active, phase: 'complete', scanId: rescanned }
  await next(t)
  // 批次和其已完成的重扫独立读取。轮询继续时不再读已经终结的批次。
  await next(t)
  assert.equal(store.automaticCleanup?.operationId, automaticClean)
  assert.equal(store.automaticCleanup?.processed, 2)
  assert.equal(store.cleanup?.operationId, manualClean)
  assert.equal(store.scanId, rescanned)
  assert.deepEqual(requested, [manualClean, automaticClean, automaticClean])
  assert.deepEqual(notices.map(([, , text]) => text), ['后台缓存检查完成', '扫描完成', '清理完成\n请重新扫描以刷新占用。', '清理完成'])
})
