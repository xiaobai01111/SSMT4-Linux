import assert from 'node:assert/strict'
import test from 'node:test'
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
