import assert from 'node:assert/strict'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

// 每个测试进程只导入一次真实 Electron 主入口。
test('启动报告的异常消失后，主进程保留本次正常回执', { timeout: 5000 }, async t => {
  const { run } = await startMain(t, { reportAttention: true })
  run.ready.resolve()
  const window = await run.loaded.promise
  // 启动报告有异常，窗口需要提示；复查正常后不能继续注入旧故障。
  assert.ok(window.options.webPreferences.additionalArguments.includes('--ssmt4-startup-issue'))
  const { value } = await window.invoke('metadata', 'check')
  assert.equal(value.mode, 'normal')
  assert.equal(value.items.some(row => row.id === 'startup'), false)
  // 取消令牌只属于当前在途检查，旧令牌不能取消下一轮复查。
  const token = 'f614dbfc-e1ee-4dce-b983-9ff540fdca50', other = '4946f073-a8ac-400e-a9e2-cd154f18c709'
  const check = window.invoke('metadata', 'check', token)
  assert.equal(await window.invoke('metadata', 'check', other), null)
  assert.deepEqual(await window.invoke('metadata:cancel-check', other), { value: { requested: false } })
  assert.deepEqual(await window.invoke('metadata:cancel-check', token), { value: { requested: true } })
  assert.equal((await check).errorCode, 'METADATA_CHECK_CANCELLED')
  assert.deepEqual(await window.invoke('metadata:cancel-check', token), { value: { requested: false } })
  const completed = await window.invoke('metadata', 'check', other)
  assert.equal(completed.value.reportId, value.reportId)
  assert.deepEqual(await window.invoke('metadata:cancel-check', other), { value: { requested: false } })
  window.emitIpc('quit')
  assert.equal(await run.exited.promise, 0)
})
