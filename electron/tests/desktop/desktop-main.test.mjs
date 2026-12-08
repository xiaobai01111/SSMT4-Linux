import assert from 'node:assert/strict'
import { access, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { nativeTheme } from '../fixtures/main-electron.mjs'
import { startMain } from '../fixtures/main-startup.mjs'

test('迁移待办在静态窗口打开存储设置，预览不覆盖已保存高度，重启等待排空', { timeout: 5000 }, async t => {
  // 明确阻塞写者关闭，允许观察收到重启请求和真正重启之间的状态。
  const held = Promise.withResolvers()
  const browser = Promise.withResolvers()
  const { root, run, calls, plan, closed, restart, hello } = await startMain(t, { pending: true, holdClose: held.promise, holdBrowserClose: browser.promise })
  // ready 前绑定会话目录，确保 Chromium 不会在默认配置下创建第二份会话。
  const profile = run.paths.get('sessionData')
  const userData = run.paths.get('userData')
  assert.equal(profile, join(root, 'data', 'electron'))
  assert.equal(userData, profile)
  assert.equal(run.window, undefined)
  run.ready.resolve()
  const window = await run.loaded.promise
  const url = new URL(window.webContents.mainFrame.url)
  assert.equal(url.protocol, 'file:')
  assert.equal(url.hash, '#/settings?section=general')
  assert.equal(window.options.webPreferences.devTools, false)
  assert.ok(!window.options.webPreferences.additionalArguments.includes('--ssmt4-desktop-dev'))
  assert.equal(window.handlers.has('ssmt4:onboarding'), false)
  assert.equal(window.handlers.has('ssmt4:onboarding-complete'), false)
  assert.ok(window.options.webPreferences.additionalArguments.includes('--ssmt4-resource-missing'))
  // 原生覆盖层订阅系统主题变化，拖动预览和持久高度必须分别保留。
  assert.equal(window.overlay.height, 51)
  window.emitIpc('preview-titlebar', 63)
  assert.equal(window.overlay.height, 63)
  nativeTheme.shouldUseDarkColors = true
  nativeTheme.emit('updated')
  assert.equal(window.color, '#0e1015')
  window.emitIpc('preview-titlebar', null)
  assert.equal(window.overlay.height, 51)

  // 在线报告与选择必须各自核对当前 Chromium 业务对象。
  const checked = await window.invoke('metadata', 'check')
  assert.equal(checked.value.mode, 'normal')
  assert.equal(checked.value.rebuiltAt, 1712345000456)
  // 普通窗口可确认预览中的完整档案项目，不借用恢复窗口的权限或观察数据。
  assert.equal(checked.value.browserProfileRebuiltAt, 1712345000789)
  const reportId = checked.value.reportId
  const profileSelection = { reportId, items: [checked.value.browserProfileRebuild.items[1].id] }
  assert.equal((await window.invoke('metadata', 'rebuild-browser-profile', profileSelection)).value.pending, true)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), profileSelection)
  const selection = { reportId: checked.value.reportId, items: [{ id: checked.value.items[0].id, action: 'accept' }] }
  assert.ok((await window.invoke('metadata', 'plan', selection)).value)
  const rebuild = { reportId, items: [checked.value.rebuild.items[0].id] }
  assert.ok((await window.invoke('metadata', 'rebuild', rebuild)).value)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), rebuild)
  assert.deepEqual(run.browserPhases, ['check', 'check', 'check'])
  // 渲染通信失败时原生报告可用，但不能声称浏览器项目已核对。
  const send = window.webContents.send
  window.webContents.send = () => { throw new Error('renderer IPC unavailable') }
  assert.ok((await window.invoke('metadata', 'check')).value)
  assert.ok((await window.invoke('metadata', 'plan', selection)).value)
  assert.ok((await window.invoke('metadata', 'rebuild', rebuild)).value)
  window.webContents.send = send

  // 窗口只请求宿主重启，并在页面、下载与日志排空后发送封存回执。
  const reply = await window.invoke('storage', 'restart')
  await run.browserClosing.promise
  assert.equal(window.isDestroyed(), false)
  assert.deepEqual(run.browserPhases, ['check', 'check', 'check', 'close'])
  assert.equal(run.browserFlushes, 0)
  assert.equal(await readFile(restart, 'utf8'), 'restart')
  await assert.rejects(access(closed), { code: 'ENOENT' })
  browser.resolve()
  assert.equal(reply.state.pending, true)
  // 浏览器先刷盘；原生关闭回执仍须等待日志宿主完成。
  await run.draining.promise
  await assert.rejects(access(closed), { code: 'ENOENT' })
  assert.equal(run.browserFlushes, 1)
  held.resolve()
  assert.equal(await run.exited.promise, 0)
  assert.equal(await readFile(closed, 'utf8'), hello.sessionId)
  const trace = await readFile(calls, 'utf8')
  assert.doesNotMatch(trace, /metadata-session|storage-bootstrap/)
  assert.match(trace, /browser-observe .+ file:\/\/ start/)
  assert.match(trace, /browser-observe .+ file:\/\/ check\nui-metadata check\nui-metadata rebuild-browser-profile\nui-metadata browser-observe .+ file:\/\/ check\nui-metadata plan/)
  assert.match(trace, /browser-observe .+ file:\/\/ check\nui-metadata rebuild\n/)
  assert.match(trace, /ui-metadata check --browser-unavailable\nui-metadata plan --browser-unavailable\nui-metadata rebuild --browser-unavailable\n/)
  assert.match(trace, /browser-observe .+ file:\/\/ close\n$/)
})
