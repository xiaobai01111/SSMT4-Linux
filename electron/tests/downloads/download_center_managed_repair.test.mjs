import assert from 'node:assert/strict'
import test from 'node:test'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'

// 安装代次超过 JS 安全整数，往返都必须保留完整十进制文本。
const gameId = 'fixture-game', jobId = '9223372036854775807', token = 'ca'.repeat(16)
const target = [gameId, jobId]
const change = { path: 'Game Assets/missing.pak', kind: 'add' }

test('补件只传已登记游戏、安装代次和冻结令牌，不接受路径或发布选项', async t => {
  const { client, requests } = await fixture(t, { reply(stream, request) {
    respond(stream, request.op === 'repairFiles' ? { items: [change], total: 101 } : { ok: true })
  } })
  const { call } = windowFor(client)
  // 这些畸形参数必须在 IPC 边界拒绝，原生协议不接收任意路径。
  for (const args of [
    ['repairPreview', ...target, 'other-release'], ['repairApply', gameId, Number(jobId), token],
    ['repairApply', ...target, token, '/another/body'], ['repairCancel', ...target, '../another/token'],
    ['repairFiles', ...target, token, '100'], ['repairFiles', ...target, token, 0, 1000],
  ]) assert.equal(await call(...args), null)
  assert.deepEqual(requests, [])
  // 文件页游标不替代冻结令牌，所有后续动作仍绑定原安装代次。
  assert.deepEqual(await call('repairPreview', ...target), { value: { ok: true } })
  assert.deepEqual(await call('repairFiles', ...target, token, 100), { value: { items: [change], total: 101 } })
  assert.deepEqual(await call('repairApply', ...target, token), { value: { ok: true } })
  assert.deepEqual(await call('repairCancel', ...target, token), { value: { ok: true } })
  assert.deepEqual(requests, [
    { op: 'repairPreview', gameId, jobId }, { op: 'repairFiles', gameId, jobId, token, offset: 100 },
    { op: 'repairApply', gameId, jobId, token }, { op: 'repairCancel', gameId, jobId, token },
  ])
})

test('修复回读不把别的任务、矛盾计划或替换现有文件投影为可补回', async t => {
  const installed = { gameDir: '/installation', jobId, channel: 'preview', quality: '', online: false }
  const status = { gameId, installed, imported: null, importChannels: [], externalUpdate: null, error: null }
  const core = { jobId, token }
  // 无需发行方下载与已无缺件都是有效终态，不等于可执行的补件计划。
  const ready = { ...core, phase: 'ready', version: '1.2.3', missingFiles: 1, downloadBytes: 0 }
  const valid = [ready, { ...core, phase: 'publisherOnly', error: 'only a launcher' },
    { ...ready, phase: 'healthy', missingFiles: 0 }, { ...ready, phase: 'interrupted', error: 'host shut down' }]
  const invalid = [{ ...ready, jobId: '1' }, { ...ready, phase: 'unknown' }, { ...ready, missingFiles: 0 },
    { ...ready, phase: 'complete', error: 'write failed' }, { ...ready, phase: 'publisherOnly' }, { ...ready, version: '' },
    { ...ready, phase: 'applying', progress: { stage: 'scanning', completed: 0, total: 1 } },
    { ...ready, phase: 'applying', progress: { stage: 'writing', completed: 2, total: 1 } }]
  // 除了状态和进度相互矛盾，还必须拒绝没有活动安装的补件回执。
  const replies = [...valid, ...invalid].map(repair => ({ ...status, repair }))
  replies.push({ ...status, installed: null, repair: ready }, { items: [{ ...change, kind: 'replace' }], total: 1 })
  const { client } = await fixture(t, { reply: stream => respond(stream, replies.shift()) })
  const { call } = windowFor(client)
  for (const repair of valid) assert.deepEqual(await call('gameStatus', gameId), { value: { ...status, repair } })
  for (let i = 0; i <= invalid.length; i++) assert.equal((await call('gameStatus', gameId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  // 交付给页面的明细只能新增缺件，不能把替换文件呈现为补件。
  assert.equal((await call('repairFiles', ...target, token, 0)).errorCode, 'DOWNLOAD_INVALID_REPLY')
})
