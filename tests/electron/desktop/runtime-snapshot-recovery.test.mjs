import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

test('运行快照损坏后的正常窗口使用随包声明并保留资源维护入口', { timeout: 5000 }, async t => {
  const { run, calls } = await startMain(t, { runtimeUnavailable: true, reason: '运行快照摘要不匹配' })
  run.ready.resolve()
  const window = await run.loaded.promise
  // 单独的故障标记指向资源维护，正常数据库会话和受控更新通道仍可用。
  const { additionalArguments } = window.options.webPreferences
  assert.ok(additionalArguments.includes('--ssmt4-runtime-unavailable'))
  assert.ok(!additionalArguments.includes('--ssmt4-database-unavailable'))
  assert.ok(window.handlers.has('ssmt4:resource-check'))
  // 不去调用被拒绝的活动快照助手；已验证的随包表仍能交付给正常主文档。
  const sender = window.webContents
  const event = { sender, senderFrame: sender.mainFrame, returnValue: undefined }
  window.ipcEvents.get('ssmt4:runtime-declarations')(event, 'modules')
  assert.ok(event.returnValue?.data.gameProfileDefaults)
  assert.doesNotMatch(await readFile(calls, 'utf8'), /^runtime-declarations$/m)
  window.requestClose()
  assert.equal(await run.exited.promise, 0)
})
