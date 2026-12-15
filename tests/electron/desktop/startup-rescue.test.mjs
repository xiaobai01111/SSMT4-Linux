import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { registerHooks } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { pathToFileURL } from 'node:url'
import { Window } from 'happy-dom'
import { windowScripts } from '../../../scripts/build/windowScripts.ts'
import { app, dialog, prepareElectron } from '../fixtures/main-electron.mjs'
import { loadPreload } from '../fixtures/coverage-preload.cjs'

async function rescue(t) {
  // 私有回执、档案路径和只读助手共用这一轮的临时目录。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-rescue-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const receipt = { frames: [] }
  globalThis.rescueControl = {
    retry(value) {
      if (receipt.disconnected) throw new Error('disconnected')
      receipt.frames.push(value)
    },
  }
  t.after(() => { delete globalThis.rescueControl })
  const profile = join(root, 'profile')
  const token = randomUUID()
  const run = prepareElectron(root, { profile })
  const partitions = []
  const registrations = []
  const fixture = new URL('../fixtures/main-electron.mjs', import.meta.url).href
  // 沿用主窗口的帧、生命周期和 IPC 夹具，补足隔离分区预加载注册。
  globalThis.rescueSession = { fromPartition(name) {
    partitions.push(name)
    return { registerPreloadScript: data => registrations.push(data) }
  } }
  app.getLocale = () => 'en-US'
  app.commandLine.appendSwitch = t.mock.fn()
  t.after(() => {
    delete globalThis.rescueSession
    delete app.commandLine.appendSwitch
    delete app.getLocale
  })
  // 按原生入口的握手顺序传参，页面只能收到前两个公开字段。
  const initial = { SSMT4_STARTUP_RESCUE: JSON.stringify([3, 'test-build', profile, token]), SSMT4_HOST_BINARY: join(root, 'helper') }
  for (const [key, value] of Object.entries(initial)) {
    const old = process.env[key]
    process.env[key] = value
    t.after(() => { if (old === undefined) delete process.env[key]; else process.env[key] = old })
  }
  // 独立救援入口不借用测试进程的关闭描述符；业务、权限和文件回执沿用生产实现。
  const electron = `export * from "${fixture}"; export const session = globalThis.rescueSession`
  const hook = registerHooks({ resolve(name, context, next) {
    if (name === 'electron') return next('data:text/javascript,' + encodeURIComponent(electron), context)
    if (name.endsWith('/launcher.mjs')) return next('data:text/javascript,export function watchWindowShutdown(){return globalThis.rescueControl}', context)
    return next(name, context)
  } })
  try { await import('../../../electron/entry/startup-rescue.mjs') } finally { hook.deregister() }
  // Chromium 进入就绪前就要完成隔离，尤其不能先使用默认崩溃目录。
  assert.equal(process.env.SSMT4_STARTUP_RESCUE, undefined)
  assert.deepEqual([...run.paths], [['userData', profile], ['sessionData', profile], ['crashDumps', profile]])
  assert.equal(run.window, undefined)
  run.ready.resolve()
  const owner = await run.loaded.promise
  // 加载窗口只能在声明的临时分区取得一份预加载，主页面不共享通道。
  const preferences = owner.options.webPreferences
  assert.deepEqual(partitions, ['startup-rescue'])
  assert.equal(preferences.partition, partitions[0])
  assert.equal(registrations.length, 1)
  assert.equal(registrations[0].type, 'frame')
  assert.equal(preferences.sandbox && preferences.contextIsolation, true)
  assert.equal(preferences.nodeIntegration || preferences.devTools, false)
  assert.ok(!preferences.additionalArguments.join('').includes(token))
  assert.deepEqual([...owner.handlers.keys()].sort(), ['ssmt4:metadata:portable-settings', 'ssmt4:startup-rescue:retry'])
  // 加载回执与原生首帧不同，只有后者应显示窗口。
  owner.show = t.mock.fn()
  owner.emit('ready-to-show')
  assert.equal(owner.show.mock.callCount(), 1)
  return { owner, registration: registrations[0], receipt, token, root }
}

async function render(t, { owner, registration }) {
  const prefs = owner.options.webPreferences
  const url = new URL(owner.webContents.mainFrame.url)
  const html = await readFile(url, 'utf8')
  // 从实际 HTML 取控件和翻译键，避免用自制节点掩盖界面结构变化。
  const window = new Window({ settings: { disableJavaScriptEvaluation: true, disableCSSFileLoading: true } })
  const { document } = window
  document.body.innerHTML = html.split('<body>')[1].split('</body>')[0]
  Object.assign(globalThis, { window, document })
  t.after(async () => {
    delete globalThis.window
    delete globalThis.document
    delete globalThis.ssmt4Rescue
    await window.happyDOM.abort()
  })
  // 先注册隔离会话端口，再执行浏览器窗口自己的渲染器。发送方始终是已装载的主帧。
  const { renderer } = loadPreload(pathToFileURL(registration.filePath), prefs.additionalArguments, true)
  const calls = []
  renderer.invoke = async (channel, ...args) => {
    const sender = owner.webContents
    calls.push([channel, ...args])
    return owner.handlers.get(channel)({ sender, senderFrame: sender.mainFrame }, ...args)
  }
  // 单测直接执行入口源码，打包后的预加载脚本另由真实救援窗口验证。
  assert.equal(pathToFileURL(prefs.preload).href, new URL('../../../.nuxt/windows/render.cjs', import.meta.url).href)
  await import('../../../src/' + windowScripts['render.cjs'])
  window.dispatchEvent(new window.Event('DOMContentLoaded'))
  const find = key => document.getElementById('rescue-' + key)
  const send = async (key, name = 'click') => {
    // 模拟来自窗口的输入。直接调用 DOM click 的非可信事件应被拒绝。
    const event = new window.Event(name, { cancelable: true })
    Object.defineProperty(event, 'isTrusted', { value: true })
    find(key).dispatchEvent(event)
    await setImmediate()
  }
  assert.equal(document.title, 'Read-only startup rescue')
  assert.equal(document.documentElement.lang, 'en')
  assert.match(find('reason').textContent, /3 consecutive/)
  const diagnostic = JSON.parse(find('diagnostic').textContent)
  assert.equal(diagnostic.mode, 'read-only')
  assert.equal(diagnostic.consecutiveFailures, 3)
  return { calls, find, send, renderer }
}

async function checkPortable(t, { root, owner }, { calls, find, send, renderer }) {
  const dialogNode = find('portable-dialog')
  const code = find('portable-code')
  const verify = find('portable-verify')
  const preview = find('portable-preview')
  // 救援窗口复用可移植包端口，但从分派层拒绝写入能力。
  assert.equal(await owner.invoke('metadata:portable-settings', 'export'), null)
  assert.equal(await owner.invoke('metadata:portable-settings', 'apply', randomUUID()), null)
  await send('portable-open')
  assert.equal(dialogNode.open, false)
  assert.match(find('portable-status').textContent, /No file was selected/)
  // 后端协议替身只接受只读验证，回执带上不应渲染的额外字段。
  const id = randomUUID()
  const path = join(root, 'fixture.json')
  t.mock.method(dialog, 'showOpenDialog', async () => ({ canceled: false, filePaths: [path] }))
  await writeFile(process.env.SSMT4_HOST_BINARY, `#!${process.execPath}
const { readFileSync, writeFileSync } = require('node:fs')
const reply = value => writeFileSync(1, JSON.stringify(value))
const data = JSON.parse(readFileSync(0, 'utf8'))
const id = ${JSON.stringify(id)}
const action = process.argv.at(-1)
if (action === 'portable-select' && data.path === ${JSON.stringify(path)}) {
  reply({ ticket: 'private', value: { id, status: 'selected' } })
} else if (action === 'portable-readonly' && data.ticket === 'private' && data.recoveryCode === 'a'.repeat(64)) {
  reply({ value: { id, status: 'preview', sourceId: 'source', homeGameIds: ['first','second'], homeGameSelected: 'second', secret: 'private' } })
} else process.exitCode = 1
`, { mode: 0o700 })
  // 等待真实 IPC 结束，避免依赖子进程的机器启动时间。
  const invoke = renderer.invoke
  let pending
  renderer.invoke = (...args) => (pending = invoke(...args))
  const request = async (...args) => { await send(...args); await pending; await setImmediate() }
  await request('portable-open')
  assert.equal(dialogNode.open, true)
  // 未通过格式检查的恢复码不能发送，取消也必须释放候选。
  code.value = 'invalid'
  await send('portable-code', 'input')
  assert.equal(verify.disabled, true)
  await send('portable-dialog', 'cancel')
  assert.deepEqual(calls.at(-1), ['ssmt4:metadata:portable-settings', 'discard', id])
  assert.equal(code.value, '')
  await request('portable-open')
  // 首次返回失败可以原地重试；第二次提交的大写值应由界面转为小写。
  for (const digit of ['b', 'A']) {
    code.value = digit.repeat(64)
    await send('portable-code', 'input')
    assert.equal(verify.disabled, false)
    await request('portable-form', 'submit')
    assert.equal(code.value, '')
    assert.equal(find('portable-error').hidden, digit === 'A')
  }
  // 核验成功会消费候选，关闭只清理展示内容，不能再丢弃已消费的票据。
  assert.match(preview.textContent, /source[\s\S]+first, second/)
  assert.doesNotMatch(preview.textContent, /private/)
  assert.equal(preview.hidden, false)
  await send('portable-close')
  assert.equal(calls.at(-1)[1], 'verify')
  assert.equal(preview.textContent, '')
  assert.equal(dialogNode.open, false)
}

test('启动救援只允许隔离页只读预览，二次确认后才可写入唯一重试回执', { timeout: 6000 }, async t => {
  const entry = await rescue(t)
  const page = await render(t, entry)
  const { find, send } = page
  const { owner, receipt, token } = entry
  await checkPortable(t, entry, page)
  const confirmation = find('confirmation')
  // 取消或脚本合成点击均不能代替第二次确认。
  find('retry').click()
  assert.equal(confirmation.open, false)
  await send('retry')
  assert.equal(confirmation.open, true)
  await send('cancel')
  assert.equal(confirmation.open, false)
  await send('confirm')
  assert.deepEqual(receipt.frames, [])
  // 即使来自同一窗口，哈希导航和额外参数也不能用于写回。
  const frame = owner.webContents.mainFrame
  const url = frame.url
  frame.url += '#other'
  assert.equal(await owner.invoke('startup-rescue:retry'), false)
  frame.url = url
  assert.equal(await owner.invoke('startup-rescue:retry', receipt), false)
  // 发送失败后窗口继续运行并恢复确认按钮，用户可以再次尝试。
  receipt.disconnected = true
  await send('retry')
  await send('confirm')
  assert.deepEqual(receipt.frames, [])
  assert.equal(find('error').hidden, false)
  assert.equal(find('confirm').disabled, false)
  // 首次成功写入后立即进入退出状态，任何后续请求都应拒绝。
  receipt.disconnected = false
  await send('confirm')
  assert.deepEqual(receipt.frames, [token])
  assert.equal(await owner.invoke('startup-rescue:retry'), false)
})
