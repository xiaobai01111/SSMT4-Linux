import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import { createLogger, errorDetails, rendererErrors } from '../../../src/diagnostics/logging.ts'

// 同一条业务事件覆盖宿主入口接受的所有可选字段。
const entry = {
  module: 'download', event: 'repair', message: '修复任务失败', code: 'DOWNLOAD_REPAIR',
  cause: '临时文件缺失', stack: '示例堆栈', file: 'src/repair.ts', line: 23, taskId: 'task-7', durationMs: 30,
}

test('桌面前端显式提交 INFO、WARNING、ERROR，调用者不能替换来源', async () => {
  const sent = []
  const bridge = { async write(event) { sent.push(event) } }
  const log = createLogger(bridge, () => assert.fail('写入成功时无需回退'))
  const levels = { info: 'INFO', warning: 'WARNING', error: 'ERROR' }
  // 构造带额外字段的调用对象，确保它不能覆盖等级、会话和来源。
  const supplied = { ...entry, level: 'DEBUG', source: 'Rust', sessionId: 'external' }
  for (const method of Object.keys(levels)) await log[method](supplied)
  assert.deepEqual(sent, Object.values(levels).map(level => ({ ...entry, level })))
})

test('浏览器和 IPC 故障都回退为单行文本，且不回显用户数据', async () => {
  const lines = []
  const secret = 'OpaqueCredentialValidAsIdentifier'
  const log = createLogger(undefined, line => lines.push(line))
  // 交付失败提示不重放事件，也不把自定义事件名当作内置说明。
  await log.warning({ module: secret, event: secret, code: secret, message: `内部\n${secret}` })
  await log.info(entry)
  const bridge = { async write() { throw new Error('TransportSecret') } }
  const operationId = 'aa2c81ec-c245-49cb-bd11-132a976c9704'
  const desktop = createLogger(bridge, line => lines.push(line), operationId)
  await desktop.error({ ...rendererErrors.vue, message: 'PrivateMessage', code: 'PrivateCode' })
  await desktop.info(entry)
  assert.equal(lines.length, 2)
  assert.match(lines[0], /^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3} WARNING \[frontend\] 前端诊断未能交给桌面宿主$/)
  assert.match(lines[1], / ERROR \[frontend\] Vue 组件执行失败 \[诊断 aa2c81ec-c245-49cb-bd11-132a976c9704\]$/)
  assert.doesNotMatch(lines.join('\n'), /OpaqueCredential|TransportSecret|PrivateMessage|PrivateCode/)
})

test('前端诊断保留原堆栈和有界的原因链', () => {
  const error = new Error('上层出错', { cause: new Error('底层出错') })
  assert.deepEqual(errorDetails(error), { cause: '上层出错\n底层出错', stack: error.stack })
  assert.equal(errorDetails('字符串拒绝理由').cause, '字符串拒绝理由')
  // 异常 cause 可以自引用，回调也可能抛出不可读取的对象。
  error.cause = error
  assert.equal(errorDetails(error).cause.split('\n').length, 8)
  const unusual = Proxy.revocable(new Error(), {})
  unusual.revoke()
  assert.equal(errorDetails(unusual.proxy).cause, '无法读取前端错误详情')
})

function runPreload(argv, reply = () => 'ok', path = '../../preload.cjs') {
  // 沙盒仅提供 Electron API 和裁剪过的进程对象。
  const source = readFileSync(new URL(path, import.meta.url), 'utf8')
  const exposed = {}
  const calls = []
  const listeners = new Map()
  const require = name => {
    assert.equal(name, 'electron')
    return {
      contextBridge: { exposeInMainWorld(key, value) { exposed[key] = value } },
      ipcRenderer: {
        send: (...args) => { calls.push(args) },
        on: (event, listener) => listeners.set(event, listener),
        async invoke(...args) {
          calls.push(args)
          return reply(...args)
        },
      },
    }
  }
  runInNewContext(source, { require, process: { argv } })
  return { exposed, calls, listeners }
}

test('Preload 只公开固定写入通道和合法的会话标识', async () => {
  const session = '8e1e076a-e5d1-4050-8fa1-721fc3b6ea1c'
  const { exposed, calls } = runPreload(['electron', '--ssmt4-log-session=' + session, '--ssmt4-observe-browser', '--secret=test'])
  // 固定键集合保证页面不会拿到完整的 argv 或可选通道参数。
  assert.deepEqual(Object.keys(exposed), ['ssmt4Logging', 'ssmt4Diagnostics', 'ssmt4Preferences', 'ssmt4BrowserStorage', 'ssmt4Desktop'])
  assert.deepEqual(Object.keys(exposed.ssmt4Diagnostics), ['openViewer', 'storagePolicy', 'setStoragePolicy'])
  assert.deepEqual(Object.keys(exposed.ssmt4Preferences), ['read', 'set', 'githubToken', 'previewTitlebarHeight'])
  assert.deepEqual(Object.keys(exposed.ssmt4Logging), ['sessionId', 'write', 'writeBatch'])
  assert.equal(exposed.ssmt4Logging.sessionId, session)
  await assert.doesNotReject(() => exposed.ssmt4Logging.write(entry))
  exposed.ssmt4Preferences.previewTitlebarHeight(48)
  assert.deepEqual(calls, [['ssmt4:logging:write', entry], ['ssmt4:preview-titlebar', 48]])
  // 独立 Electron 启动及格式异常时仍然可调用写入接口。
  const malformed = runPreload(['electron', '--ssmt4-log-session=secret'])
  assert.equal(malformed.exposed.ssmt4Logging.sessionId, undefined)
  assert.equal(typeof malformed.exposed.ssmt4Logging.write, 'function')
})

test('主页面预加载只转发查看器与存储策略的固定动作', async () => {
  const policy = { enabled: true, maxFileMiB: 1, maxFileAgeSeconds: 0, maxSessionMiB: 0, maxFiles: 0,
    maxTotalMiB: 0, maxDays: 0, compress: true, rawGameCapture: true }
  const settings = runPreload(['electron'], () => ({ ok: true, value: policy }))
  const config = settings.exposed.ssmt4Diagnostics
  // 即使页面传入来源、历史动作或路径，也不会多转发参数或更改通道。
  assert.equal(await config.openViewer('fixture'), undefined)
  assert.equal(await config.storagePolicy('logFiles'), policy)
  assert.equal(await config.setStoragePolicy(policy, '/private'), policy)
  assert.deepEqual(settings.calls, [
    ['ssmt4:diagnostics:open-viewer'],
    ['ssmt4:diagnostics:storage-policy'],
    ['ssmt4:diagnostics:set-storage-policy', policy],
  ])
})

test('查看器预加载转交静态文案，只暴露实时分页和两种固定历史动作', async () => {
  const messages = { 'logViewer.live.missed': '{count} events missed' }
  const argv = ['electron', '--ssmt4-log-language=en', `--ssmt4-log-messages=${encodeURIComponent(JSON.stringify(messages))}`]
  const viewer = runPreload(argv, () => ({ ok: true, value: [] }), '../../desktop/log-viewer/preload.cjs')
  assert.deepEqual(Object.keys(viewer.exposed), ['ssmt4LiveLogs'])
  // 查看器不接收推送，也没有主页面写入或设置接口。
  assert.equal(viewer.listeners.size, 0)
  const bridge = viewer.exposed.ssmt4LiveLogs
  assert.deepEqual(Object.keys(bridge), ['language', 'messages', 'page', 'logFiles', 'logFile'])
  assert.equal(bridge.language, 'en')
  assert.equal(bridge.messages['logViewer.live.missed'], messages['logViewer.live.missed'])
  const name = '2026-11-27-[6cb998a9-a295-44ca-99b2-76cec2534bf4].log'
  // 调用者附带的游标、目录和范围不能越过 preload 的固定接口。
  await bridge.page({ after: 0 })
  await bridge.logFiles('/tmp')
  await bridge.logFile(name, { offset: 0 })
  assert.deepEqual(viewer.calls, [
    ['ssmt4:diagnostics:live-page'], ['ssmt4:diagnostics:history', 'logFiles'],
    ['ssmt4:diagnostics:history', 'logFile', name],
  ])
})

test('Preload 将固定失败状态转换为本地拒绝', async () => {
  // 用未识别的回执模拟异常来源，原始回执不能出现在任何拒绝文本中。
  const failures = [
    ['unauthorized', '日志调用来自未授权的页面'],
    ['invalid', '前端日志字段无效或过长'],
    ['unavailable', '前端日志转发失败'],
    ['PrivateReply', '前端日志转发失败'],
  ]
  for (const [status, message] of failures) {
    const { exposed } = runPreload(['electron'], () => status)
    await assert.rejects(() => exposed.ssmt4Logging.write(entry), { message })
  }
})

test('日志设置桥区分正常拒绝与含诊断号的操作故障', async () => {
  const { exposed: denied } = runPreload(['electron'], () => ({ ok: false }))
  assert.equal(await denied.ssmt4Diagnostics.openViewer(), null)
  assert.equal(await denied.ssmt4Diagnostics.setStoragePolicy({}), null)
  const failure = { error: '无法保存日志存储设置', operationId: 'c693210d-0d8d-41ca-a669-f13baf4500c0' }
  const { exposed } = runPreload(['electron'], () => failure)
  assert.deepEqual(await exposed.ssmt4Diagnostics.setStoragePolicy({}), failure)
})

test('Preload 隔离 IPC 本身的异常细节', async () => {
  // 未注册 handler 或页面关闭时，Electron 的 invoke 可能直接拒绝。
  // 页面仍收到与转发不可用一致的固定消息。
  const { exposed } = runPreload(['electron'], () => { throw new Error('PrivateInvokeFailure') })
  await assert.rejects(() => exposed.ssmt4Logging.write(entry), { message: '前端日志转发失败' })
  await assert.rejects(() => exposed.ssmt4Diagnostics.openViewer(), { message: '无法打开日志窗口' })
  await assert.rejects(() => exposed.ssmt4Diagnostics.storagePolicy(), { message: '无法读取日志存储设置' })
  await assert.rejects(() => exposed.ssmt4Diagnostics.setStoragePolicy({}), { message: '无法保存日志存储设置' })
  const { exposed: viewer } = runPreload(['electron'], () => { throw new Error('PrivateInvokeFailure') }, '../../desktop/log-viewer/preload.cjs')
  // 独立窗口的历史桥同样只返回固定语义键。
  await assert.rejects(() => viewer.ssmt4LiveLogs.logFiles(), { message: 'logViewer.history.readFailed' })
})

test('超长堆栈和按 UTF-8 超限的文本保留其余诊断字段', async () => {
  const events = []
  const log = createLogger({ write: value => Promise.resolve(events.push(value)) })
  // 两种内容分别触及字节上限和 JSON 转义后的上限，均不能阻断原异常。
  const stacks = ['界'.repeat(6000), '\u0001'.repeat(3000)]
  await Promise.all(stacks.map(stack => log.error({ ...entry, stack })))
  // 两条错误都必须独立交付，截断不能丢失诊断类别。
  assert.equal(events.length, 2)
  for (const event of events) {
    assert.equal(event.stack, '…[已截断]')
    assert.equal(event.cause, entry.cause)
    assert.equal(event.code, entry.code)
    assert.equal(event.taskId, entry.taskId)
  }
})
