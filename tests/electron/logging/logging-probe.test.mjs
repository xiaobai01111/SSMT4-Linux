import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { bindSystemInfo } from '../../../electron/ipc/probes.mjs'
import { bindLogging } from '../../../electron/ipc/diagnostics/bindings.mjs'
import { resilientLog } from '../../../electron/transport/log/resilient-log.mjs'

async function probeFixture(t) {
  const directory = await mkdtemp(join(tmpdir(), 'ssmt4-probe-'))
  const helper = join(directory, 'probe')
  // 将探测进程限定到本次临时目录，避免读取实际 GPU 或改动用户配置。
  const previous = process.env.SSMT4_HOST_BINARY
  process.env.SSMT4_HOST_BINARY = helper
  t.after(() => {
    if (previous === undefined) delete process.env.SSMT4_HOST_BINARY
    else process.env.SSMT4_HOST_BINARY = previous
    return rm(directory, { recursive: true, force: true })
  })
  const page = new URL('file:///app/index.html')
  const listeners = new Map(), logs = []
  const contents = { mainFrame: { url: page.href }, ipc: { handle: (key, fn) => listeners.set(key, fn) } }
  bindLogging(contents, page, { electron: entry => logs.push(entry) })
  bindSystemInfo(contents, page, directory)
  // 保留实际注册的主帧对象，避免把权限校验的空回执误认成探测失败。
  const frame = { sender: contents, senderFrame: contents.mainFrame }
  const script = body => writeFile(helper, `#!${process.execPath}\n${body}`, { mode: 0o700 })
  return { listeners, logs, page, frame, script }
}

test('系统探测回执损坏时记录原因，重复刷新与恢复各有对应记录', async t => {
  const { listeners, logs, frame, script } = await probeFixture(t)
  // 单次转发 Rust 组装的快照。探针失败时保留主机和另一条图形接口，并关联本窗口的诊断。
  function reply(cause) {
    const result = { selection: ['DRI_PRIME=1'], memory: 4096, gl: { renderer: 'fixture' },
      native: cause ? null : { gpus: [] }, probeErrors: cause ? { native: { error: '原生系统探测失败。', cause } } : undefined }
    return script(`if (JSON.stringify(process.argv.slice(2)) !== '["ui-host-info","desktop"]') process.exit(3)
console.log(${JSON.stringify(JSON.stringify(result))})`)
  }
  await reply('原生助手返回了无效 JSON')
  const inspect = listeners.get('ssmt4:system-info')
  const broken = await inspect(frame)
  assert.equal(broken.native, null)
  assert.deepEqual(broken.selection, ['DRI_PRIME=1'])
  assert.equal(broken.memory, 4096)
  assert.equal(broken.gl.renderer, 'fixture')
  assert.equal((await inspect(frame)).probeErrors.native.operationId, broken.probeErrors.native.operationId)
  assert.equal(logs.length, 1)
  assert.equal(broken.probeErrors.native.operationId, logs[0].operationId)
  assert.equal(broken.probeErrors.gl, undefined)
  assert.match(logs[0].cause, /无效 JSON/)
  const nativeEvidence = JSON.stringify(logs)
  assert.doesNotMatch(nativeEvidence, /private_probe_input/, '显卡探测日志不得包含无效的原生回执正文')
  assert.doesNotMatch(broken.probeErrors.native.error, /private_probe_input/)
  // 同样是有效 JSON，错误形状说明协议不兼容，须与语法故障分开记录。
  await reply('系统探测回执缺少 GPU 列表')
  await inspect(frame)
  assert.match(logs[1].cause, /GPU/)
  // 完整回执恢复到可读状态时只写一次恢复事件。
  await reply()
  const restored = await inspect(frame)
  assert.deepEqual(restored.native.gpus, [])
  assert.equal(restored.probeErrors, undefined)
  assert.equal(logs[2].level, 'INFO')
})

test('同一主帧的固定查询合并在途读取，额外参数不能借用已授权请求', async t => {
  const { listeners, frame, script } = await probeFixture(t)
  // 进程号仅用于证明并发读取来自同一助手，避免依赖计时或执行先后顺序。
  const snapshot = memory => script(`console.log(JSON.stringify({ selection: [], memory: ${memory} }))`)
  await snapshot('process.pid')
  const inspect = listeners.get('ssmt4:system-info')
  const [first, second, denied, foreign] = await Promise.all([
    inspect(frame), inspect(frame), inspect(frame, 'ui-storage'), inspect({ ...frame, senderFrame: null }),
  ])
  assert.ok(first.memory > 0)
  assert.equal(second.memory, first.memory)
  assert.equal(denied, null)
  assert.equal(foreign, null)
  // 下一轮读取不能继续返回上一轮的缓存。
  await snapshot(0)
  assert.equal((await inspect(frame)).memory, 0)
})

test('依赖探测只接受主帧无参数请求，故障不会把未知标成缺失', async t => {
  const { listeners, page, frame: event, script, logs } = await probeFixture(t)
  // 工具与库都通过原生检查，无需读取测试机的软件包库；会话状态不从包名推断。
  const fixture = {
    electron: 'available', libarchive: 'available', vulkan: 'available', bsdtar: 'available', getent: 'available', umu: 'available',
    systemdRun: 'available', systemctl: 'available', systemdUser: 'unavailable', cgroup: 'unknown',
    bwrap: 'present', gamemode: 'available', mangohud: 'available', gamescope: 'available', cp: 'available',
  }
  // 助手只应收到固定子命令，不允许调用者通过 IPC 注入目标、程序或路径。
  const reply = body => script(`if (JSON.stringify(process.argv.slice(2)) !== '["ui-system-dependencies","desktop"]') process.exit(3)\n${body}`)
  const snapshot = value => reply(`console.log(${JSON.stringify(JSON.stringify(value))})`)
  await snapshot(fixture)
  const inspect = listeners.get('ssmt4:system-dependencies')
  assert.equal(await inspect(event, '/bin/sh'), null)
  assert.equal(await inspect({ ...event, senderFrame: { url: page.href } }), null)
  assert.deepEqual(await inspect(event), fixture)
  // 故障只返回空回执。未验证和当前运行时的展示由依赖页负责。
  // 无法解释的状态码与进程故障一样，不能留下上一次的可用标记。
  await snapshot({ ...fixture, cp: 'ready' })
  assert.equal(await inspect(event), null)
  assert.equal(await inspect(event), null)
  assert.equal(logs.length, 1)
  // 同一探测入口的语法错误只记录类别，不能回显 stdout 摘录。
  await reply('console.log("private_dependency_input")')
  assert.equal(await inspect(event), null)
  assert.match(logs[1].cause, /无效 JSON/)
  const dependencyEvidence = JSON.stringify(logs)
  assert.doesNotMatch(dependencyEvidence, /private_dependency_input/, '依赖探测日志不得包含无效的标准输出')
  await reply('process.exit(3)')
  assert.equal(await inspect(event), null)
  // 不同故障不共用编号，恢复后只报告一次。
  assert.notEqual(logs[1].operationId, logs[2].operationId)
  await snapshot(fixture)
  assert.deepEqual(await inspect(event), fixture)
  assert.deepEqual(logs.map(event => event.level), ['ERROR', 'ERROR', 'ERROR', 'INFO'])
})

test('页面可在短暂断线后首次投递，满额及未接收的游戏事件有可读统计', async () => {
  let attempts = 0, failures = 0, summary, received
  const writer = await resilientLog(async () => {
    if (!attempts++) throw new Error('helper not ready')
    return {
      sessionId: 'b73d658c-5c7b-4ead-8966-248fd465868f', async electron(row) { summary = row },
      request: async (action, { events }) => {
        assert.equal(action, 'batch')
        received = events
        return { accepted: events.length, dropped: 0 }
      }, close: async () => {},
    }
  }, () => { failures++ })
  const sessions = []
  // 新发布的写者先唤醒观察器，随后才向写者提交断线统计。
  const unsubscribe = writer.onWriter(channel => sessions.push(channel?.sessionId))
  try {
    const events = Array.from({ length: 64 }, (_, i) => ({ level: 'INFO', message: `offline-${i}` }))
    // 共用 64 个事件席位，额外的一条不能让等待队列继续增长。
    const pending = writer.request('batch', { events })
    const notSent = { captureKind: 'writerUnavailable', delivery: 'notSent' }
    await assert.rejects(writer.send({ level: 'ERROR', message: 'overflow-private' }), notSent)
    await assert.rejects(writer.external({ level: 'WARNING', message: 'game-private' }), notSent)
    assert.deepEqual(await pending, { accepted: events.length, dropped: 0 })
    // 恢复后必须有原来那批事件，而不是只有丢弃数；正文不能进入恢复摘要。
    assert.deepEqual(received.map(row => row.message), events.map(row => row.message))
    assert.ok(received.every(row => Number.isFinite(Date.parse(row.timestamp))))
    assert.equal(failures, 1)
    assert.deepEqual(sessions, [undefined, writer.sessionId])
    assert.deepEqual(summary.fields, { notAccepted: 2, unconfirmed: 0, ERROR: 1, WARNING: 1 })
    assert.match(summary.message, /确定未接收 2 条，交付未确认 0 条/)
    assert.doesNotMatch(JSON.stringify(summary), /private/)
  } finally {
    unsubscribe()
    await writer.close()
  }
})

test('长时间无写者和退出均结束页面等待，不能把未发送事件报成成功', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const offline = () => Promise.reject(new Error('offline'))
  const writer = await resilientLog(offline, () => {})
  const send = () => assert.rejects(writer.send({ level: 'ERROR', message: 'pending' }), { delivery: 'notSent' })
  // 不等待真实重连时钟，也不依赖测试机的调度顺序。
  const expired = send()
  t.mock.timers.tick(4000)
  await expired
  const closing = send()
  // 退出和到期是独立路径。退出须放行等待者，不能等到下一次重连才拒绝。
  const drained = writer.close()
  await assert.doesNotReject(Promise.all([closing, drained]), '写者关闭必须结束在途等待')
})
