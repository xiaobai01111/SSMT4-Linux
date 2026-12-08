import assert from 'node:assert/strict'
import test from 'node:test'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'

// 使用不适合转成 JS 数字的导入代次；页面也不能代替宿主提供渠道和磁盘路径。
const gameId = 'fixture-game', jobId = '9223372036854775807', token = 'ab'.repeat(16)
const check = 'checkGameDirectoryUpdate', apply = 'applyGameDirectoryUpdate', files = 'gameDirectoryUpdateFiles'
const change = { path: '资料盘/资源 A.pak', kind: 'replace' }

test('外部更新套接字只能接收导入代次和冻结计划的选择值', async t => {
  const { client, requests } = await fixture(t, { reply(stream, request) {
    respond(stream, request.op === files ? { items: [change], total: 101 } : { ok: true })
  } })
  const { call, invoke, event } = windowFor(client)
  assert.equal(await invoke({ ...event, senderFrame: {} }, apply, gameId, jobId, token), null)
  // 不省略多余的文件路径、目标 URL 或清单，即使其他参数有效也拒绝。
  for (const args of [
    [check, gameId, jobId, 'global', 'hd'], [check, gameId, jobId, { url: 'https://example.test' }],
    [apply, gameId, Number(jobId), token], [apply, gameId, jobId, '/tmp/frozen'],
    [apply, gameId, jobId, token, '/tmp/game'], [files, gameId, jobId, token, '100'],
    [files, gameId, jobId, token, -1], [files, gameId, jobId, token, 2 ** 32],
  ]) assert.equal(await call(...args), null)
  assert.deepEqual(requests, [])
  // 空字符串是已确认的默认画质键，不是缺少选择。
  assert.deepEqual(await call(check, gameId, jobId, ''), { value: { ok: true } })
  assert.deepEqual(await call(files, gameId, jobId, token, 100), { value: { items: [change], total: 101 } })
  assert.deepEqual(await call(apply, gameId, jobId, token), { value: { ok: true } })
  assert.deepEqual(requests, [
    { op: check, gameId, jobId, quality: '' }, { op: files, gameId, jobId, token, offset: 100 }, { op: apply, gameId, jobId, token },
  ])
})

test('摘要不接受无效阶段，翻页不展示越界路径或超出预览规模的数据', async t => {
  const externalUpdate = { token, phase: 'checking', quality: '', version: '', downloadBytes: 0, added: 0, replaced: 0 }
  const status = { gameId, imported: null, importChannels: [''], externalUpdate, error: null }
  const replies = [status, { ...status, externalUpdate: { ...externalUpdate, phase: 'downloaded' } },
    { items: [{ ...change, path: '../escape' }], total: 1 }, { items: Array(101).fill(change), total: 101 }, { ok: false }]
  const { client } = await fixture(t, { reply: stream => respond(stream, replies.shift()) })
  const { call } = windowFor(client)
  // 检查尚未冻结时没有版本；有效的加载回执应完整传给页面。
  assert.deepEqual(await call('gameStatus', gameId), { value: status })
  assert.equal((await call('gameStatus', gameId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  for (let i = 0; i < 2; i++) assert.equal((await call(files, gameId, jobId, token, 0)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  // 即使没有 error 字段，ok=false 也不代表原地更新已提交。
  assert.equal((await call(apply, gameId, jobId, token)).errorCode, 'DOWNLOAD_INVALID_REPLY')
})

test('已受理的更新保留故障原因码，拒绝非字符串代码', async t => {
  const errorCode = 'GAME_IMPORT_ACCESS_DENIED'
  const externalUpdate = { token, phase: 'interrupted', quality: '', version: '1.0.0', downloadBytes: 10,
    added: 0, replaced: 1, error: '权限被拒绝', errorCode }
  const status = { gameId, imported: null, importChannels: [], externalUpdate, error: null }
  const replies = [status, { ...status, externalUpdate: { ...externalUpdate, errorCode: [errorCode] } }]
  const { client } = await fixture(t, { reply: stream => respond(stream, replies.shift()) })
  const { call } = windowFor(client)
  assert.deepEqual(await call('gameStatus', gameId), { value: status })
  assert.equal((await call('gameStatus', gameId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
})
