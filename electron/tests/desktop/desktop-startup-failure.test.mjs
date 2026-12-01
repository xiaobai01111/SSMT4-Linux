import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

// 独立进程中的失败不会影响正常启动用例的事件监听和退出状态。
test('主窗口装载失败先写故障诊断，再用非零状态退出', { timeout: 5000 }, async t => {
  const held = Promise.withResolvers()
  const { run, calls } = await startMain(t, { loadFailure: new Error('页面资源无法装载'), holdClose: held.promise })
  run.ready.resolve()
  await run.draining.promise
  // 排空开始时必须已经提交原始失败，避免 Rust 监督端只拿到一个空退出码。
  const evidence = run.logged.find(event => event.event === 'window_load_failed')
  assert.equal(evidence.cause, '页面资源无法装载')
  assert.equal(evidence.code, 'ELECTRON_LOAD_WINDOW')
  assert.equal(run.relaunches, 0)
  held.resolve()
  assert.equal(await run.exited.promise, 1)
  assert.match(await readFile(calls, 'utf8'), /session eof\n$/)
})
