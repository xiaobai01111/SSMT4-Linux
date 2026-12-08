import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

test('安全修复仅授权主页面的零参数操作，只交付公开检查结果', { timeout: 5000 }, async t => {
  const { run, calls } = await startMain(t, { recovery: true })
  run.ready.resolve()
  const window = await run.loaded.promise
  const contents = window.webContents
  // 同地址的子帧没有主文档身份，不能启动原生修复。
  const invoke = window.handlers.get('ssmt4:metadata')
  assert.equal(invoke({ sender: contents, senderFrame: { url: contents.mainFrame.url } }, 'safe-repair'), null)
  for (const extra of [undefined, null, { kind: 'config-game' }, '--browser-unavailable']) {
    assert.equal(await window.invoke('metadata', 'safe-repair', extra), null)
  }
  // 安全修复从本机重读目标，不接收渲染器提供的类别或开关。
  const result = await window.invoke('metadata', 'safe-repair')
  assert.equal(result.value.outcome, 'repaired')
  assert.equal(result.value.reportRebuilt, true)
  assert.equal(result.value.report.items[0].state, 'changed')
  assert.equal(result.value.report.pending, false)
  // 只有最终的公开报告能回到页面，修复见证和私有载荷仍留在宿主。
  assert.doesNotMatch(JSON.stringify(result), /private|payload|witness/)
  assert.deepEqual((await readFile(calls, 'utf8')).trim().split('\n'), ['ui-preferences', 'ui-metadata safe-repair'])
})
