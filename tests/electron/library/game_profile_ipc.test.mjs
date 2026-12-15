import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { primaryDisplaySize } from '../../../src/windows/display.ts'
import { bindGameProfiles } from '../../../electron/ipc/library/game-profiles.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

function bridge(run, openPath = async () => '', root = '/fixture', writer, screen) {
  // IPC 模拟使用同一个窗口对象和主帧对象，便于单独替换其中一个来验证拒绝条件。
  const page = new URL('file:///fixture/index.html')
  let invoke
  const mainFrame = { url: page.href + '#/' }
  const contents = { mainFrame, ipc: { handle: (_channel, handler) => { invoke = handler } } }
  // 直接调用注册的处理器，仍保留来自 Electron 的 sender 和 senderFrame 两项身份。
  bindGameProfiles(contents, page, { root, run, openPath, writer, displaySize: () => primaryDisplaySize(screen) })
  return { call: (...args) => invoke({ sender: contents, senderFrame: mainFrame }, ...args), invoke, contents }
}

test('启动等待同游戏已发出的保存，且不能提交草稿作为启动输入', async t => {
  const saved = Promise.withResolvers()
  // 断言失败时也释放保存队列，后面的用例会复用同一个游戏 ID。
  t.after(() => saved.resolve({}))
  const calls = []
  const { call } = bridge(async (_root, [action, game, payload]) => {
    calls.push([action, game, payload])
    return action === 'save' ? saved.promise : { completed: true }
  })
  const write = call('save', 'fixture', '{}')
  // 启动在保存请求仍未返回时到达，模拟关闭编辑窗口和立即点 Dock 启动。
  const launch = call('launch', 'fixture')
  assert.deepEqual(calls, [])
  // 另一个请求不能跳过写盘确认；独立的非法请求也不会进入宿主。
  assert.ok((await call('launch', 'fixture', '{}')).error)
  assert.deepEqual(calls, [['save', 'fixture', '{}']])
  saved.resolve({})
  // 执行器只能看到游戏 ID；写入使用的配置文本不会成为启动参数。
  assert.deepEqual(await write, { value: {} })
  assert.deepEqual(await launch, { value: { completed: true } })
  assert.deepEqual(calls.at(-1), ['launch', 'fixture', undefined])
})

test('带基线的保存可以传输两份档案，快捷操作沿用单份限制', async () => {
  // 只验证字节数，桥接层不解析配置内容。宿主内部命令也不能直接从页面调用。
  const { call } = bridge((_root, [, , payload]) => Buffer.byteLength(payload))
  const mib = 1024 * 1024
  const pair = 'x'.repeat(16 * mib)
  assert.deepEqual(await call('save', 'fixture', pair), { value: pair.length })
  assert.ok((await call('save', 'fixture', 'x'.repeat(20 * mib + 1))).error)
  assert.ok((await call('patch', 'fixture', pair)).error)
  assert.ok((await call('edit', 'fixture', '{}')).error)
})

test('发行方启动绑定当前游戏和安装代次，不接受脚本、路径或配置', async t => {
  const { root } = await nativeWorkspace(t, `
    test "$*:$#" = "ui-game-profile launch-publisher fixture 9007199254740993:4"
    test -z "$(cat)"
    printf '%s\\n' '{"completed":true}'
  `)
  const { call } = bridge(undefined, undefined, root)
  for (const args of [['/tmp/launcher.exe'], ['01'], [5], ['9007199254740993', '{}'], []]) {
    assert.ok((await call('launch-publisher', 'fixture', ...args)).error)
  }
  assert.deepEqual(await call('launch-publisher', 'fixture', '9007199254740993'), { value: { completed: true } })
})

test('保存关闭单游戏的配置可返回清理阶段代码，而不是成功回执', async t => {
  // 已保存的配置和未完成的部署清理是两个结果，页面要能区分二者。
  const defaults = { info: {}, launch: { migotoEnabled: false }, runtime: {} }
  const payload = JSON.stringify({ expected: { launch: { migotoEnabled: true } }, draft: defaults, defaults, replace: [] })
  const { root } = await nativeWorkspace(t, `
    test "$*:$#" = "ui-game-profile edit fixture:3"
    test "$(cat)" = '${payload}'
    printf '{"kind":"businessError","operationId":"%s","errorCode":"MIGOTO_CLEANUP_PARTIAL"}\\n' "$SSMT4_OPERATION_ID" >&2
    printf '{"operationId":"%s","level":"ERROR","cause":"无法确认部署清理结果"}\\n' "$SSMT4_OPERATION_ID" >&2
    exit 65
  `)
  // 验证转发的原生诊断号，而不是只检查窗口能显示通用失败。
  const { call, contents } = bridge(undefined, undefined, root)
  const events = []
  attachDiagnostics(contents, { native: event => events.push(event), electron: event => events.push(event) })
  const result = await call('save', 'fixture', payload)
  assert.equal(result.errorCode, 'MIGOTO_CLEANUP_PARTIAL')
  assert.equal(result.value, undefined)
  assert.equal(result.error, '无法确认部署清理结果')
  assert.match(result.operationId, /^[0-9a-f-]{36}$/)
  assert.deepEqual(events.map(event => [event.level, event.operationId]), [['ERROR', result.operationId]])
})

test('启动和预览将原生导入错误码与诊断编号传给页面', async t => {
  // 预览能单独报告目录拒绝；实际启动时无法确认目录状态是另一种故障。
  const { root } = await nativeWorkspace(t, `
    case "$2" in
      preview) code=GAME_IMPORT_ACCESS_DENIED ;;
      launch) code=GAME_IMPORT_STATUS_UNKNOWN ;;
      *) exit 2 ;;
    esac
    printf '{"kind":"businessError","operationId":"%s","errorCode":"%s"}\\n' "$SSMT4_OPERATION_ID" "$code" >&2
    printf '{"operationId":"%s","level":"ERROR","cause":"无法核实导入目录"}\\n' "$SSMT4_OPERATION_ID" >&2
    exit 65
  `)
  const { call, contents } = bridge(undefined, undefined, root)
  attachDiagnostics(contents, { native: () => {}, electron: () => {} })
  // 启动需要已有资料，只允许预览携带草稿配置。
  const preview = await call('preview', 'fixture', '{}')
  const launch = await call('launch', 'fixture')
  assert.equal(preview.errorCode, 'GAME_IMPORT_ACCESS_DENIED')
  assert.equal(launch.errorCode, 'GAME_IMPORT_STATUS_UNKNOWN')
  for (const failure of [preview, launch]) {
    assert.equal(failure.value, undefined)
    assert.equal(failure.error, '无法核实导入目录')
    assert.match(failure.operationId, /^[0-9a-f-]{36}$/)
  }
})

test('目录动作只在原主帧获授权时打开宿主核对的路径', async () => {
  const opened = []
  const { call, invoke, contents } = bridge(() => ({ path: '/saved/prefix' }), async path => {
    opened.push(path)
    return ''
  })
  // 即便网页地址相同，也不能从 iframe 或已卸载的旧帧发起系统动作。
  const frame = { url: contents.mainFrame.url }
  assert.ok((await invoke({ sender: contents, senderFrame: frame }, 'open-prefix', 'fixture', '/draft')).error)
  assert.ok((await call('read', '../fixture')).error)
  assert.deepEqual(opened, [])
  // 拒绝草稿目录不应影响主帧打开 Rust 返回的真实目标。
  assert.deepEqual(await call('open-prefix', 'fixture', '/saved/prefix'), { value: { path: '/saved/prefix' } })
  assert.deepEqual(opened, ['/saved/prefix'])
})

const session = '6cb998a9-a295-44ca-99b2-76cec2534bf4'
test('应用主窗口的游戏配置通道不再接受任何历史动作', async () => {
  const calls = []
  const { call } = bridge((_root, request) => { calls.push(request) })
  // 旧客户端即使附带合法的游戏 ID 和会话号，也不能通过配置接口读取日志。
  assert.ok((await call('log-catalog')).error)
  assert.ok((await call('log-catalog', 'fixture')).error)
  for (const action of ['log-sessions', 'log-evidence', 'open-log-session']) {
    const args = action === 'log-sessions' ? ['fixture'] : ['fixture', session]
    assert.ok((await call(action, ...args)).error)
  }
  assert.deepEqual(calls, [])
})

const gameToken = session.replaceAll('-', '')

test('会话查询与终止仅接受授权主帧和精确的游戏 ID／令牌', async () => {
  const calls = []
  const { call, invoke, contents } = bridge((_root, request) => {
    calls.push(request)
    return request[0] === 'session' ? { phase: 'running', token: gameToken } : { completed: true }
  })
  // 相同页面地址不等于同一个授权主帧；两个已知拒绝都必须在执行器前结束。
  const frame = { url: contents.mainFrame.url }
  assert.ok((await invoke({ sender: contents, senderFrame: frame }, 'session', 'fixture')).error)
  assert.ok((await invoke({ sender: {}, senderFrame: contents.mainFrame }, 'stop', 'fixture', gameToken)).error)
  assert.ok((await call('session', '../fixture')).error)
  assert.ok((await call('session', 'fixture', undefined)).error)
  assert.ok((await call('stop', 'fixture')).error)
  assert.ok((await call('stop', 'fixture', gameToken, 1234)).error)
  // 用数字、常见 UUID 变体和包含换行的值覆盖令牌边界。
  for (const token of [1234, { pid: 1234 }, session, gameToken.toUpperCase(), gameToken + '\n', ' ' + gameToken, gameToken.slice(1)]) {
    assert.ok((await call('stop', 'fixture', token)).error)
  }
  assert.deepEqual(calls, [])
  assert.deepEqual(await call('session', 'fixture'), { value: { phase: 'running', token: gameToken } })
  assert.deepEqual(await call('stop', 'fixture', gameToken), { value: { completed: true } })
  assert.deepEqual(calls, [['session', 'fixture', undefined], ['stop', 'fixture', gameToken]])
})

test('重开窗口可读取并终止未完成的启动，配置保存不会阻塞会话控制', async t => {
  // 保留正在处理的启动和保存请求，模拟同一程序内原窗口已经不可用。
  const launch = Promise.withResolvers()
  const save = Promise.withResolvers()
  t.after(() => { launch.resolve({ completed: true }); save.resolve({}) })
  let state = { phase: 'idle' }
  const run = (_root, [action, , token]) => {
    if (action === 'launch') {
      state = { phase: 'running', token: gameToken }
      return launch.promise
    }
    if (action === 'save') return save.promise
    if (action === 'session') return state
    if (token !== gameToken) throw new Error('游戏会话已变更。')
    state = { phase: 'stopping', token: gameToken }
    return { completed: true }
  }
  const oldWindow = bridge(run)
  const started = oldWindow.call('launch', 'fixture')
  const writing = oldWindow.call('save', 'fixture', '{}')
  // 让原窗的启动和保存先进入执行器，重开窗口时才能查询尚未回执的会话。
  await Promise.resolve()
  const reopened = bridge(run)
  assert.ok((await reopened.call('stop', 'fixture', '0'.repeat(32))).error)
  assert.deepEqual(await reopened.call('session', 'fixture'), { value: { phase: 'running', token: gameToken } })
  assert.deepEqual(await reopened.call('stop', 'fixture', gameToken), { value: { completed: true } })
  assert.deepEqual(await reopened.call('session', 'fixture'), { value: { phase: 'stopping', token: gameToken } })
  // 如果宿主回执缺少对应状态所需的令牌，界面不能把它当成可操作会话。
  state = { phase: 'idle', token: gameToken }
  assert.ok((await reopened.call('session', 'fixture')).error)
  state = { phase: 'running' }
  assert.ok((await reopened.call('session', 'fixture')).error)
  state = { phase: 'idle' }
  assert.deepEqual(await reopened.call('session', 'fixture'), { value: state })
  launch.resolve({ completed: true })
  save.resolve({})
  assert.deepEqual(await started, { value: { completed: true } })
  assert.deepEqual(await writing, { value: {} })
})

async function captureFixture(t) {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-game-log-'))
  const helper = join(root, 'helper.cjs')
  const env = { SSMT4_HOST_BINARY: helper, SSMT4_GAME_LOG_FD: '9', SSMT4_GAME_DISPLAY_SIZE: 'stale', SSMT4_RUNTIME_NODE: 'old' }
  // 故意设置继承值，区分桌面为本次启动公布的 fd 与调用进程环境。
  const previous = Object.entries(env).map(([name]) => [name, process.env[name]])
  t.after(() => {
    for (const [name, value] of previous) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
    return rm(root, { recursive: true, force: true })
  })
  const runtime = { module: 'graphics.dxvk', event: 'output', level: 'INFO', message: 'DXVK: v3.1.1' }
  const captureWarnings = [
    { kind: 'collectorDropped' },
    { kind: 'relayDropped', count: 3, detail: '/private/helper' },
    { kind: 'relayUnavailable' },
    { kind: 'rawOutputTruncated', count: 3 }, { kind: 'rawOutputIncomplete', detail: '/private/raw.log' },
    { kind: '/private/helper' },
    { kind: 'writerDropped', count: 99 },
  ]
  // 测试助手把日志和业务回执分别写入 fd 3 和 stdout，不能复用同一帧。
  // 助手的进程内断言经退出码传回，IPC 的成功回执也证明了 argv 和 stdin 符合协议。
  const source = `#!/usr/bin/env node
const { equal } = require('node:assert/strict')
const { readFileSync, writeSync } = require('node:fs')
const fd = process.env.SSMT4_GAME_LOG_FD ?? null
const [, , command, action, id, ...extra] = process.argv
equal(command, 'ui-game-profile')
equal(process.env.SSMT4_RUNTIME_NODE, undefined)
equal(['fixture', 'warnings', 'failed'].includes(id), true)
equal(extra.length, 0)
if (fd === '3') {
  const row = ${JSON.stringify(JSON.stringify(runtime) + '\n')}
  writeSync(3, id === 'warnings' ? row.repeat(2) + 'private-native-row\\n' : row)
}
const input = readFileSync(0, 'utf8')
const receipt = JSON.stringify(action === 'session' ? { phase: 'idle' }
  : action === 'stop' ? { completed: input === ${JSON.stringify(gameToken)} && fd === null }
  : id === 'failed' ? { captureWarnings: ${JSON.stringify(captureWarnings)} }
  : id === 'warnings' ? { completed: true, captureWarnings: ${JSON.stringify(captureWarnings)} }
  : { fd, size: process.env.SSMT4_GAME_DISPLAY_SIZE, ...(action === 'launch' && { completed: true }) })
if (action !== 'stop') equal(input, '')
if (action === 'session') equal(fd, null)
equal(writeSync(1, receipt), Buffer.byteLength(receipt), '助手回执写入不完整')
if (id === 'failed') {
  const operationId = process.env.SSMT4_OPERATION_ID
  const business = JSON.stringify({ kind: 'businessError', operationId, errorCode: 'GAME_OR_PREFIX_BUSY' }) + '\\n'
  writeSync(2, business)
  const failure = JSON.stringify({ operationId, level: 'ERROR', cause: '游戏或前缀正在使用，请稍后重试。' }) + '\\n'
  equal(writeSync(2, failure), Buffer.byteLength(failure), '助手诊断写入不完整')
  writeSync(2, 'node: 本地补充输出 /private/path\\n')
  process.exitCode = 42
}
`
  // 使用真正的子进程退出协议，而不是替换 Electron 内部的 spawn。
  await writeFile(helper, source, { mode: 0o700 }).catch(cause => {
    throw new Error('创建游戏日志助手夹具失败', { cause })
  })
  Object.assign(process.env, env)
  return { root, runtime }
}

test('启动助手无需开窗便通过私有 fd 3 转发到宿主，其他操作不借用通道', async t => {
  const { root, runtime } = await captureFixture(t)
  const seen = []
  const { call } = bridge(undefined, undefined, root, { request(action, { events }) {
    seen.push([action, events])
    return { accepted: events.length, dropped: 0, rejected: 0 }
  } }, { getPrimaryDisplay: () => ({ detected: true, size: { width: 1600, height: 900 }, scaleFactor: 1.5 }) })
  // 同一助手也处理查询和终止，只有启动可以取得采集通道。
  assert.deepEqual(await call('read', 'fixture'), { value: { fd: null } })
  assert.deepEqual(await call('launch', 'fixture'), { value: { fd: '3', size: '2400x1350', completed: true } })
  assert.deepEqual(await call('session', 'fixture'), { value: { phase: 'idle' } })
  assert.deepEqual(await call('stop', 'fixture', gameToken), { value: { completed: true } })
  assert.deepEqual(seen, [['externalBatch', [runtime]]])
})

test('游戏正常和异常退出都合并采集告警，保留业务错误及原始诊断号', async t => {
  const { root, runtime } = await captureFixture(t)
  const warnings = t.mock.method(console, 'warn', () => {})
  // fd 转发器和 Rust 分别传输各自的告警，业务失败不能短路任一来源。
  let interruptedDelivery
  const { call, contents } = bridge(undefined, undefined, root, { request(action, { events }) {
    assert.equal(action, 'externalBatch')
    if (interruptedDelivery) return Promise.reject({ captureKind: 'writerUnavailable', delivery: interruptedDelivery })
    const dropped = events.filter(event => event.event === runtime.event).length
    // 损坏帧另发采集器摘要，不把摘要也计成原生侧已拒收的游戏记录。
    return { accepted: events.length - dropped, dropped, rejected: 0 }
  } })
  const events = []
  attachDiagnostics(contents, { electron() {}, native: event => events.push(event) })
  // 两层各自观察到的帧故障只形成一个标记，写者的计数不接受助手覆盖。
  assert.deepEqual(await call('launch', 'warnings'), { value: { completed: true, captureWarnings: [
    { kind: 'collectorDropped' }, { kind: 'relayDropped', count: 3 }, { kind: 'relayUnavailable' },
    { kind: 'rawOutputTruncated' }, { kind: 'rawOutputIncomplete' },
    { kind: 'writerDropped', count: 2 },
  ] } })
  assert.equal(warnings.mock.callCount(), 1)
  // 助手非零退出时，界面要拿到原生诊断和两个通道的告警，而不是成功回执或一句泛化文本。
  interruptedDelivery = 'unconfirmed'
  const failed = await call('launch', 'failed')
  assert.equal(events.length, 1)
  assert.equal(failed.operationId, events[0].operationId)
  assert.equal(failed.errorCode, 'GAME_OR_PREFIX_BUSY')
  assert.equal(failed.error, '游戏或前缀正在使用，请稍后重试。')
  assert.deepEqual(failed.captureWarnings, [
    { kind: 'collectorDropped' }, { kind: 'relayDropped', count: 3 }, { kind: 'relayUnavailable' },
    { kind: 'rawOutputTruncated' }, { kind: 'rawOutputIncomplete' },
    { kind: 'writerUnavailable', count: 1 },
  ])
  assert.equal(warnings.mock.callCount(), 2)
  // 同样的退出错误，只有写前断管才有确定未接收的条数。
  interruptedDelivery = 'notSent'
  const offline = await call('launch', 'failed')
  assert.deepEqual(offline.captureWarnings.at(-1), { kind: 'writerNotAccepted', count: 1 })
})
