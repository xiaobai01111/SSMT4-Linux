import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { bindSystemInfo } from '../desktop/system-info.mjs'
import { bindLogging } from '../shared/ipc.mjs'
import { resilientLog } from '../shared/resilient-log.mjs'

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
  // 通过实际的子进程和监听入口返回损坏的 JSON，同时保留独立的 OpenGL 回执。
  const gl = JSON.stringify('{"renderer":"fixture"}')
  function reply(output) {
    return script('console.log(process.argv[2] === "ui-opengl" ? ' + gl + ' : ' + JSON.stringify(output) + ')')
  }
  await reply('private_probe_input')
  const inspect = listeners.get('ssmt4:system-info')
  const broken = await inspect(frame)
  assert.equal(broken.native, null)
  assert.equal(broken.gl.renderer, 'fixture')
  assert.equal((await inspect(frame)).probeErrors.native.operationId, broken.probeErrors.native.operationId)
  assert.equal(logs.length, 1)
  assert.equal(broken.probeErrors.native.operationId, logs[0].operationId)
  assert.equal(broken.probeErrors.gl, undefined)
  assert.match(logs[0].cause, /private_probe_input/)
  assert.doesNotMatch(broken.probeErrors.native.error, /private_probe_input/)
  // 同样是有效 JSON，错误形状说明协议不兼容，须与语法故障分开记录。
  await reply('{}')
  await inspect(frame)
  assert.match(logs[1].cause, /GPU/)
  // 完整回执恢复到可读状态时只写一次恢复事件。
  await reply('{"gpus":[]}')
  const restored = await inspect(frame)
  assert.deepEqual(restored.native.gpus, [])
  assert.equal(restored.probeErrors, undefined)
  assert.equal(logs[2].level, 'INFO')
})

test('依赖探测只接受主帧无参数请求，故障不会把未知标成缺失', async t => {
  const { listeners, page, frame: event, script } = await probeFixture(t)
  // 工具与库都通过原生检查，无需读取测试机的软件包库；会话状态不从包名推断。
  const fixture = {
    libarchive: 'available', vulkan: 'available', bsdtar: 'available', getent: 'available', umu: 'available',
    systemdRun: 'available', systemctl: 'available', systemdUser: 'unavailable', cgroup: 'unknown',
    bwrap: 'available', gamemode: 'available', mangohud: 'available', gamescope: 'available', cp: 'available',
  }
  // 助手只应收到固定子命令，不允许调用者通过 IPC 注入目标、程序或路径。
  const reply = body => script(`if (JSON.stringify(process.argv.slice(2)) !== '["ui-system-dependencies"]') process.exit(3)\n${body}`)
  const snapshot = value => reply(`console.log(${JSON.stringify(JSON.stringify(value))})`)
  await snapshot(fixture)
  const inspect = listeners.get('ssmt4:system-dependencies')
  assert.equal(await inspect(event, '/bin/sh'), null)
  assert.equal(await inspect({ ...event, senderFrame: { url: page.href } }), null)
  assert.deepEqual(await inspect(event), { ...fixture, electron: 'available' })
  const unknown = { ...Object.fromEntries(Object.keys(fixture).map(key => [key, 'unknown'])), electron: 'available' }
  // 无法解释的状态码与进程故障一样，不能留下上一次的可用标记。
  await snapshot({ ...fixture, cp: 'ready' })
  assert.deepEqual(await inspect(event), unknown)
  await reply('process.exit(3)')
  assert.deepEqual(await inspect(event), unknown)
})

test('写者启动失败不会阻断桌面，恢复只提交计数且不重放未确认原文', async () => {
  let attempts = 0, failures = 0, wake, summary
  // 以收到汇总作为恢复信号，不假设定时器在哪一轮事件循环触发。
  const recovered = new Promise(resolve => { wake = resolve })
  const writer = await resilientLog(async () => {
    if (!attempts++) throw new Error('helper not ready')
    return { sessionId: 'b73d658c-5c7b-4ead-8966-248fd465868f', async electron(row) { summary = row; wake() }, async close() {} }
  }, () => { failures++ })
  const sessions = []
  // 新发布的写者先唤醒观察器，随后才向写者提交断线统计。
  const unsubscribe = writer.onWriter(channel => sessions.push(channel?.sessionId))
  try {
    // 即便调用者能观察到失败，未知是否落盘的原文也不能出现在恢复回执中。
    await assert.rejects(writer.send({level:'ERROR',message:'private-raw-content'}), { message: /尚未就绪/, captureKind: 'writerUnavailable' })
    await recovered
    assert.equal(failures, 1)
    assert.deepEqual(sessions, [undefined, writer.sessionId])
    assert.equal(summary.event,'logging_reconnected')
    assert.equal(summary.fields.ERROR,1)
    assert.doesNotMatch(JSON.stringify(summary),/private-raw-content/)
  } finally {
    unsubscribe()
    await writer.close()
  }
})
