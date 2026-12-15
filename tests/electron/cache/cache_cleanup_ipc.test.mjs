import assert from 'node:assert/strict'
import test from 'node:test'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'

const operationId = '12-abc-2'
const row = { source: 'resource_updater', taskId: null, outcome: 'skipped',
  code: 'CACHE_RECHECK', reason: '文件在扫描后被替换或修改' }
// 结果数超过状态摘录的 32 条，保留第二页上的最后一条业务复核信息。
const rows = Array.from({ length: 61 }, (_, id) => ({ ...row, id: String(id) }))
const page = { operationId, items: rows.slice(0, 50), next: 50 }
const tail = { operationId, items: rows.slice(50), next: null }

test('逐项结果只由主窗口按执行号读取，跨页保留所有结果', async t => {
  const values = [page, tail, { operationId, items: [], next: null }]
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event, call } = windowFor(client)
  assert.equal(await cache({ ...event, senderFrame: {} }, 'cacheCleanPage', operationId, 0), null)
  assert.equal(await call('cacheCleanPage', operationId, 0), null)
  // 只带操作号和安全整数游标，不能借明细接口传路径或清理范围。
  const invalid = [[operationId], [operationId, -1], [operationId, '0'], ['../id', 0], [operationId, 0, ['/tmp']]]
  for (const args of invalid) assert.equal(await cache(event, 'cacheCleanPage', ...args), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await cache(event, 'cacheCleanPage', operationId, 0), { value: page })
  assert.deepEqual(await cache(event, 'cacheCleanPage', operationId, 50), { value: tail })
  assert.deepEqual(await cache(event, 'cacheCleanPage', operationId, 61), { value: { operationId, items: [], next: null } })
  assert.deepEqual(requests, [0, 50, 61].map(offset => ({ op: 'cacheCleanPage', operationId, offset })))
})

test('逐项 IPC 拒绝旧执行、异常游标和不合规结果', async t => {
  const values = [{ ...page, operationId: '12-abc-3' }, { ...page, next: '51' }, { ...page, items: [null] },
    { ...tail, items: [{ ...rows[0], source: '/tmp' }] }, { ...tail, items: [{ ...rows[0], outcome: ['unknown'] }] }]
  const { client } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event } = windowFor(client)
  // 不把损坏回执变成空页；用户应当看到读取失败并可以重试原游标。
  for (let i = 0; i < 5; i++) assert.equal((await cache(event, 'cacheCleanPage', operationId, 0)).error, 'DOWNLOAD_INVALID_REPLY')
})
