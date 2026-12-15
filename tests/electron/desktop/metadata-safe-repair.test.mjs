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
  const published = JSON.stringify(result)
  assert.doesNotMatch(published, /private|payload|witness/)
  const commands = await readFile(calls, 'utf8')
  assert.deepEqual(commands.trim().split('\n'), ['ui-preferences', 'ui-metadata safe-repair'])

  await t.test('安装副本修复不接受任意路径、任务代次或替代报告参数', async () => {
    const report = 'a'.repeat(64)
    const repair = (...args) => window.invoke('metadata', 'repair-game-evidence', ...args)
    // 拒绝溢出、非规范十进制以及路径式标识；合法任务代次仍以文本交付。
    for (const args of [['test/1', report, 'other'], ['../test/1', report], ['test/9223372036854775808', report],
      ['test/0', report], ['test/01', report], ['test/1\n', report], ['test/1', '../bad']]) assert.equal(await repair(...args), null)
    const receipt = await repair('test/9223372036854775807', report)
    assert.equal(receipt.value.reportId, report)
    const published = JSON.stringify(receipt)
    assert.doesNotMatch(published, /payload|witness|private/)
    const commands = await readFile(calls, 'utf8')
    assert.deepEqual(commands.trim().split('\n'), [
      'ui-preferences', 'ui-metadata safe-repair', `ui-metadata repair-game-evidence test/9223372036854775807 ${report}`,
    ])
  })
})
