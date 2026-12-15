import assert from 'node:assert/strict'
import test from 'node:test'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'

test('恢复校验只能接单或查询该运行号，不把其他回执当成通过', async t => {
  const job = '9007199254740993', run = '5'
  const { client, requests } = await fixture(t, { reply(stream, request) {
    const running = request.op === 'verifyGame'
    // 查询错误轮次时故意给出同一安装另一轮的成功，不能转发给页面。
    respond(stream, { action: 'verify', jobId: job, runId: run,
      phase: running ? 'running' : 'complete', verifiedFiles: running ? null : 1, error: null })
  } })
  // 同一地址不是主帧身份；非法 IPC 不得启动扫描或查询宿主。
  const { event, verify } = windowFor(client)
  const target = ['fixture', job]
  assert.equal(await verify({ ...event, senderFrame: {} }, 'verifyGame', ...target), null)
  assert.equal(await verify(event, 'uninstallGame', ...target), null)
  assert.equal(await verify(event, 'verifyGame', ...target, '/some/game'), null)
  assert.equal(await verify(event, 'gameVerificationStatus', ...target, '05'), null)
  assert.deepEqual(requests, [])

  // 大于安全整数的安装代次必须原样使用；成功只属于宿主交付的运行号。
  const accepted = await verify(event, 'verifyGame', ...target)
  assert.equal(accepted.value.phase, 'running')
  assert.equal(accepted.value.runId, run)
  assert.equal((await verify(event, 'gameVerificationStatus', ...target, '6')).errorCode, 'DOWNLOAD_INVALID_REPLY')
  const finished = await verify(event, 'gameVerificationStatus', ...target, run)
  assert.equal(finished.value.phase, 'complete')
  assert.equal(finished.value.verifiedFiles, 1)
})

test('三条套接字通道按各自动作授权，主动接单才附带诊断号', async t => {
  const envelopes = []
  const values = [{ jobId: '1', phase: 'queued' }, { operationId: 'a-b-c' },
    { jobId: '1', runId: '2', action: 'verify', phase: 'running' }, { jobId: '1', runId: '2', action: 'verify', phase: 'running' }]
  const { client } = await fixture(t, { reply(stream, _request, envelope) {
    envelopes.push(envelope)
    respond(stream, values.shift())
  } })
  const { call, cache, verify, event, contents } = windowFor(client)
  // 建立真实诊断会话，让未附带编号的请求与主动操作能被区别。
  attachDiagnostics(contents, { electron() {} })
  // 继承属性、非字符串动作和另一窗口的轮询权限都不应产生套接字消息。
  for (const op of ['__proto__', 'constructor', 'toString', ['cacheScan']]) {
    assert.equal(await call(op), null)
    assert.equal(await cache(event, op), null)
    assert.equal(await verify(event, op), null)
  }
  assert.equal(await call('gameVerificationStatus', 'demo', '1', '2'), null)
  assert.equal(await cache(event, 'verifyGame', 'demo', '1'), null)
  assert.equal(await verify(event, 'cacheScan'), null)
  assert.deepEqual(envelopes, [])

  // 逐条检查交给原生服务的信封，尤其是任务号、轮询和窗口名的绑定。
  await call('get', '1')
  await cache(event, 'cacheScan')
  await verify(event, 'verifyGame', 'demo', '1')
  await verify(event, 'gameVerificationStatus', 'demo', '1', '2')
  assert.deepEqual(envelopes.map(({ window, request, operationId }) => [window, request.op, typeof operationId]), [
    ['downloads', 'get', 'undefined'], ['cache', 'cacheScan', 'string'],
    ['game-verification', 'verifyGame', 'string'], ['game-verification', 'gameVerificationStatus', 'undefined'],
  ])
  // 扫描和校验属于两个独立的操作，不共享用户重试时的审计编号。
  assert.notEqual(envelopes[1].operationId, envelopes[2].operationId)
})
