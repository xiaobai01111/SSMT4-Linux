import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

test('窗口只读取一次宿主选定的运行快照并限制在授权主文档', { timeout: 5000 }, async t => {
  // 使用与随包模板不同的数据，避免不经业务助手也能误通过。
  const modulePaths = { demo: 'group/demo.toml' }
  const runtime = { version: '2.3.1', modulePaths, data: { demo: { enabled: true } } }
  const { run, calls } = await startMain(t, { runtime: JSON.stringify(runtime) })
  run.ready.resolve()
  const window = await run.loaded.promise
  const listener = window.ipcEvents.get('ssmt4:runtime-declarations')
  const sender = window.webContents
  const event = { sender, senderFrame: sender.mainFrame }
  listener(event, 'modules')
  assert.deepEqual(event.returnValue, runtime)
  listener(event)
  assert.deepEqual(event.returnValue, { modulePaths, demo: runtime.data.demo })
  // 即使子帧复用主文档 URL，也不能获得同一份快照。
  const other = { sender, senderFrame: { url: sender.mainFrame.url } }
  listener(other, 'modules')
  assert.equal(other.returnValue, null)
  // 同步请求不能触发新的读盘或进程启动。
  listener(event, 'modules')
  assert.equal((await readFile(calls, 'utf8')).split('\n').filter(line => line === 'runtime-declarations').length, 1)
  window.requestClose()
  assert.equal(await run.exited.promise, 0)
})
