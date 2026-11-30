import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from './fixtures/main-startup.mjs'

const reportId = 'a'.repeat(64), id = 'c'.repeat(64)

test('受限窗口仅授权主文档的恢复动作，确认重启重新读取原生待办', { timeout: 5000 }, async t => {
  const { run, hello, closed, restart, calls, plan } = await startMain(t, { managed: true, recovery: true, pending: true })
  // 在 Electron ready 之前就应选好私有隔离档案，坏库不会影响窗口建立。
  assert.equal(run.paths.get('sessionData'), hello.profile)
  assert.equal(run.window, undefined)
  run.ready.resolve()
  const window = await run.loaded.promise
  const contents = window.webContents
  // 检查实际注册的处理器，页面隐藏控件并不能替代宿主的权限隔离。
  assert.equal(new URL(contents.mainFrame.url).hash, '#/settings?section=data-recovery')
  assert.equal(window.options.webPreferences.devTools, false)
  assert.deepEqual(window.options.webPreferences.additionalArguments, ['--ssmt4-metadata-recovery'])
  assert.deepEqual([...window.handlers.keys()], ['ssmt4:metadata'])
  assert.deepEqual([...window.ipcEvents.keys()], ['ssmt4:quit'])

  // 同地址的伪子帧以及已导航的主帧都不能调用恢复。
  const invoke = window.handlers.get('ssmt4:metadata')
  assert.equal(invoke({ sender: contents, senderFrame: { url: contents.mainFrame.url } }, 'status'), null)
  const page = contents.mainFrame.url
  contents.mainFrame.url = 'https://example.org/'
  assert.equal(await window.invoke('metadata', 'status'), null)
  contents.mainFrame.url = page
  assert.equal(await window.invoke('metadata', 'apply'), null)
  assert.equal(await window.invoke('metadata', 'history', '/etc/passwd'), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'restore', path: '/tmp/x' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'restore' }, { id, action: 'accept' }] }), null)
  // 所有不合法调用都应在启动原生助手之前被拒绝。
  await assert.rejects(readFile(calls), { code: 'ENOENT' })

  // 原生报告含私有载荷；IPC 只保留字段和可显示的历史摘要。
  const status = await window.invoke('metadata', 'check')
  assert.equal(status.value.mode, 'recovery')
  assert.deepEqual(status.value.items[0].fields, ['language'])
  assert.ok(!Object.hasOwn(status.value.items[0], 'payload'))
  const history = await window.invoke('metadata', 'history', '9223372036854775807')
  assert.deepEqual(history.value, {
    rows: [{ kind: 'history', key: 'job', jobId: '9007199254740993', status: 'finished', hidden: true }], nextCursor: null,
  })
  // 过期选择必须返还诊断号，不能被替换成一次成功写入。
  const selection = { reportId, items: [{ id, action: 'restore' }] }
  const stale = await window.invoke('metadata', 'plan', { ...selection, reportId: 'b'.repeat(64) })
  assert.equal(stale.errorCode, 'METADATA_REPORT_STALE')
  assert.ok(stale.operationId)
  assert.equal((await window.invoke('metadata', 'plan', selection)).value.pending, true)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), selection)
  // 保存待办不等于重启；监督者重启也不能把受限档案标成干净关闭。
  await assert.rejects(readFile(restart), { code: 'ENOENT' })
  assert.equal((await window.invoke('metadata', 'restart')).value.pending, true)
  assert.equal(await run.exited.promise, 0)
  assert.equal(await readFile(restart, 'utf8'), 'restart')
  await assert.rejects(readFile(closed), { code: 'ENOENT' })
  assert.equal(run.relaunches, 0)
  assert.deepEqual(run.logged, [])
  assert.deepEqual((await readFile(calls, 'utf8')).trim().split('\n'), [
    'ui-metadata check', 'ui-metadata history 9223372036854775807', 'ui-metadata plan', 'ui-metadata plan', 'ui-metadata status',
  ])
})
