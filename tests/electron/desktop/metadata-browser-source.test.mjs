import assert from 'node:assert/strict'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { pathToFileURL } from 'node:url'
import { bindMetadata } from '../../../electron/ipc/recovery/metadata.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

const sessionId = '26b7833c-b564-4ce4-9512-4e13756564c0'
const digest = 'a'.repeat(64), reportId = 'b'.repeat(64)
const channel = 'ssmt4:metadata'
const action = 'check-browser-source'
const unavailable = { value: { outcome: 'unavailable' } }

async function fixture(t) {
  // 只替换原生程序；参数、stdin 和回执仍走正常的助手边界。
  const { root } = await nativeWorkspace(t, `
    test "$#" = 5
    # 两次调用均绑定同一原生会话、来源摘要和报告，快照只走 stdin。
    test "$1 $3 $4 $5" = "ui-metadata ${sessionId} ${digest} ${reportId}"
    printf '%s\n' "$2" >> commands
    case "$2" in
      browser-source-target) cat target.reply ;;
      browser-source-result) cat > snapshot; cat result.reply ;;
      *) exit 2 ;;
    esac
  `)
  function bind(readBrowserSource, options) {
    // 让读档回调改变主帧，验证异步读取完成后仍会复核授权。
    const window = ipcWindow()
    window.contents.isDestroyed = () => false
    bindMetadata(window.contents, window.page, {
      root, readBrowserSource, session: { sessionId, mode: 'normal', observeBrowser: true, ...options },
    })
    return { ...window, check: (...args) => window.invoke(channel, action, ...args) }
  }
  const target = record => writeFile(join(root, 'target.reply'), JSON.stringify(record))
  return { root, bind, target }
}

test('checks only the native-selected source and projects the result', async t => {
  const { root, bind, target } = await fixture(t)
  // 仅使用合成书签，不读取测试用户的真实 Chromium 数据。
  const records = { records: { bookmarks: { formatVersion: 1, links: [{ title: 'private' }] } }, unreadable: [], credentials: [] }
  const item = { id: digest, kind: 'browser-bookmarks', key: digest, generation: 2, state: 'matches', actions: [], fields: [] }
  const report = { mode: 'normal', pending: true, items: [item], reportId }
  // 助手之外不能看到地址或存储内容，即使回执带有额外字段。
  const nativeReply = JSON.stringify({ outcome: 'checked', report: { ...report, records }, origin: 'file://' })
  await writeFile(join(root, 'result.reply'), nativeReply).catch(cause => {
    throw new Error('无法准备来源检查的原生回执夹具', { cause })
  })
  await target({ origin: 'file://' })
  // 文件来源解析为包内静态入口，不接受由来源回执指定的本地路径。
  const { check } = bind(source => {
    assert.deepEqual(source, { address: pathToFileURL(join(root, '.output/public/index.html')).href, storageKey: 'file:///' })
    return JSON.stringify(records)
  })
  assert.deepEqual(await check(digest, reportId), { value: { outcome: 'checked', report } })
  const snapshot = JSON.parse(await readFile(join(root, 'snapshot'), 'utf8'))
  assert.deepEqual(snapshot, records)
  const commands = await readFile(join(root, 'commands'), 'utf8')
  assert.equal(commands, 'browser-source-target\nbrowser-source-result\n')
})

test('rejects arbitrary IPC data, unauthorized frames and temporary profiles before invoking native', async t => {
  const { root, bind } = await fixture(t)
  const read = () => assert.fail('must not read an unauthorized source')
  // 地址相同的子帧与不能观测旧档案的会话都不允许调用原生助手。
  const { check, handlers, event } = bind(read)
  assert.equal(await check(digest, reportId, 'http://127.0.0.1:1'), null)
  assert.equal(await check({ digest }, reportId), null)
  assert.equal(await check(digest, 'file://'), null)
  const invoke = handlers.get(channel)
  assert.equal(await invoke({ ...event, senderFrame: { url: event.senderFrame.url } }, action, digest, reportId), null)
  assert.equal(await bind(read, { mode: 'recovery' }).check(digest, reportId), null)
  assert.equal(await bind(read, { observeBrowser: false }).check(digest, reportId), null)
  const commands = readFile(join(root, 'commands'))
  await assert.rejects(commands, { code: 'ENOENT' })
})

test('cannot submit an invalid source, failed read or reading from a departed window', async t => {
  const { root, bind, target } = await fixture(t)
  const calls = []
  const unexpected = bind(source => { calls.push(source); return '{}' })
  // 拒绝 URL 的简写、路径和端口零，不能按浏览器自动规范化后的地址探测。
  for (const origin of ['https://example.net', 'http://127.1:6681', 'http://127.0.0.1:0', 'http://127.0.0.1:6681/redirect', 'file:///arbitrary/index.html']) {
    await target({ origin })
    assert.deepEqual(await unexpected.check(digest, reportId), unavailable)
  }
  assert.deepEqual(calls, [])
  // 宿主表示占用时，不尝试绕过它重新解析来源。
  await target({ outcome: 'busy' })
  assert.deepEqual(await unexpected.check(digest, reportId), { value: { outcome: 'busy' } })
  // 读档失败与合法空档案不同；私有异常只转换成固定结果。
  await target({ origin: 'http://127.0.0.1:6681' })
  const failed = bind(() => { throw new Error('private storage read error') })
  assert.deepEqual(await failed.check(digest, reportId), unavailable)
  const departed = bind(() => {
    departed.contents.mainFrame = { url: 'https://example.net' }
    return JSON.stringify({ records: {}, unreadable: [], credentials: [] })
  })
  assert.deepEqual(await departed.check(digest, reportId), unavailable)
  // 原地址重新加载也会换文档，不能仅凭同一个 URL 和进程身份接收旧读数。
  const reload = bind(() => {
    reload.contents.emit('did-start-navigation', { isMainFrame: true, isSameDocument: false })
    reload.contents.emit('did-navigate')
    return JSON.stringify({ records: {}, unreadable: [], credentials: [] })
  })
  assert.deepEqual(await reload.check(digest, reportId), unavailable)
  // 失去原主帧的授权后，读到的内容也不能再经 stdin 提交。
  const snapshot = readFile(join(root, 'snapshot'))
  await assert.rejects(snapshot, { code: 'ENOENT' })
})
