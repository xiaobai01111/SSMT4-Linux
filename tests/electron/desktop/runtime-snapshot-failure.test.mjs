import assert from 'node:assert/strict'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

test('宿主快照回执损坏时报告启动失败', { timeout: 5000 }, async t => {
  // 握手已要求使用宿主版本，缺少模块正文不能回退到随包资源打开窗口。
  const { run, frames } = await startMain(t, { runtime: '{"modulePaths":{}}' })
  run.ready.resolve()
  assert.equal(await run.exited.promise, 1)
  // 失败时没有完成窗口交接，向原生监督器保留同一条可定位的诊断。
  assert.deepEqual(frames, [])
  assert.ok(run.logged.some(event => event.event === 'window_load_failed' && event.cause === '运行快照回执无效'))
})
