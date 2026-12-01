import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { app } from '../fixtures/main-electron.mjs'
import { startMain } from '../fixtures/main-startup.mjs'

async function checkOnboarding(window, run) {
  assert.equal(await window.invoke('onboarding', '/arbitrary/database'), null)
  assert.deepEqual(await window.invoke('onboarding'), { status: 'started', version: '2.3.4' })
  assert.equal(await window.invoke('onboarding-complete', '/arbitrary/database'), null)
  // 同源 URL 不够：子帧不能触发开发库写入。
  const sender = window.webContents
  const complete = window.handlers.get('ssmt4:onboarding-complete')
  assert.equal(await complete({ sender, senderFrame: { url: sender.mainFrame.url } }), null)
  // 助手退出成功但回执仍为 started，主进程必须报告带编号的失败。
  const failure = await window.invoke('onboarding-complete')
  const failureLog = run.logged.find(event => event.code === 'ONBOARDING_COMPLETE')
  assert.match(failure.operationId, /^[\da-f-]{36}$/)
  assert.equal(failure.operationId, failureLog.operationId)
  process.env.SSMT4_TEST_ONBOARDING_REPLY = '{"status":"completed","version":"2.3.4"}'
  assert.deepEqual(await window.invoke('onboarding-complete'), { status: 'completed', version: '2.3.4' })
}

// 测试文件由 Node 启动独立进程，覆盖统计将三种启动合并回同一入口文件。
test('开发窗口记录异常 Chromium 子进程，但干净退出不计为崩溃', { timeout: 5000 }, async t => {
  const { run, hello, closed, calls } = await startMain(t, { port: '4173', managed: true })
  run.ready.resolve()
  // 开发模式只使用宿主提供的环回地址，不读取静态页路径。
  const window = await run.loaded.promise
  assert.equal(window.webContents.mainFrame.url, 'http://127.0.0.1:4173/')
  assert.equal(window.options.webPreferences.devTools, true)
  assert.ok(window.options.webPreferences.additionalArguments.includes('--ssmt4-desktop-dev'))
  await checkOnboarding(window, run)
  // GPU 辅助进程不是主窗口，异常应可诊断，不能提前退出整个应用。
  app.emit('child-process-gone', {}, { type: 'GPU', reason: 'clean-exit', exitCode: 0 })
  app.emit('child-process-gone', {}, { type: 'GPU', reason: 'oom', exitCode: 5 })
  const evidence = run.logged.filter(event => event.event.startsWith('child_'))
  assert.deepEqual(evidence.map(event => [event.level, event.target, event.fields]), [
    ['ERROR', 'electron.crash', { component: 'GPU', reason: 'oom', exitCode: 5 }],
  ])
  // 全部窗口正常关闭应继续走同一个下载与日志排空流程。
  assert.equal(window.isDestroyed(), false)
  app.emit('window-all-closed')
  assert.equal(await run.exited.promise, 0)
  const closedSession = await readFile(closed, 'utf8')
  assert.equal(closedSession, hello.sessionId)
  const trace = await readFile(calls, 'utf8')
  assert.deepEqual(trace.match(/^ui-onboarding.*$/gm), ['ui-onboarding', 'ui-onboarding complete', 'ui-onboarding complete'])
  assert.doesNotMatch(trace, /metadata-session|storage-bootstrap/)
  assert.match(trace, /browser-observe .+ http:\/\/127\.0\.0\.1:4173 start/)
  assert.match(trace, /browser-observe .+ http:\/\/127\.0\.0\.1:4173 close/)
})
