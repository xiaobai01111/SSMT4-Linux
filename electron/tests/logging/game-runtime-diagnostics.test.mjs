import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { link, mkdtemp, rename, rm, symlink, truncate, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import test from 'node:test'
import { Writable } from 'node:stream'
import { diagnostics } from '../../library/game-runtime/capture/diagnostics.mjs'
import { lineCapture } from '../../library/game-runtime/capture/line-capture.mjs'
import { nativeSettings } from '../../library/game-runtime/capture/native-settings.mjs'
import { processStatus } from '../../library/game-runtime/process-status.mjs'
import { redirectedFiles } from '../../library/game-runtime/capture/redirected-files.mjs'

async function fixtureFile(path, data, options) {
  try { await writeFile(path, data, options) }
  catch (cause) { throw new Error('无法准备原生日志夹具：' + path, { cause }) }
}

// 每次运行拥有独立目录；采集器不可能遇到其他测试留下的聚合文件。
async function fixtureDirectory(t, label) {
  const root = await mkdtemp(join(tmpdir(), `runtime-${label}-`))
  t.after(() => rm(root, { recursive: true, force: true }))
  return root
}

function protocolReceiver() {
  const frames = []
  // 每次 write 应当是一条完整帧；解析失败以写端错误暴露，不保存虚假空帧。
  const out = new Writable({ write(bytes, _, done) {
    try { frames.push(JSON.parse(bytes)); done() }
    catch (error) { done(error) }
  } })
  return { frames, out }
}

async function retireFile(from, to) {
  try { await rename(from, to) }
  catch (cause) { throw new Error('无法轮换原生日志测试文件：' + from, { cause }) }
}

function outputFixture(log, lines) {
  // 由独立子进程实际生成文件和两条管道；stdout 的 JSON 不拥有协议权限。
  return `try {
    require('node:fs').writeFileSync('steam-42.log', ${JSON.stringify(log)});
    process.stdout.write('{"kind":"exit","code":0}\\n');
    process.stderr.write(${JSON.stringify(lines)});
    process.stdout.write('x'.repeat(128 * 1024) + '\\n', () => process.kill(process.pid, 'SIGTERM'));
  } catch (cause) { throw new Error('无法写入子进程输出夹具', { cause }); }`
}

// 收到的是适配器实际生成的记录；下游不额外修改消息来“通过”断言。
function receiver() {
  const records = []
  return { records, discarded: 0, incomplete: false, ready: () => true,
    drop() { this.discarded++ }, gap() { this.incomplete = true }, record(event) { records.push(event) } }
}

function nativePlan(cwd) {
  return { config: { runtime: { mode: 'native' }, launch: { env: [] } }, env: {},
    command: [process.execPath], commandRole: 'application', files: { executable: process.execPath, cwd } }
}

test('字节块跨 UTF-8 字符和栈帧；可见正文保留，控制串、二进制和超长行不进入协议', () => {
  const sink = receiver(), source = lineCapture('application.stdout', sink)
  const driver = '[Vulkan Loader] INFO: Opening /usr/share/驱动/gpu.json'
  const text = Buffer.from(`\x1b[31m${driver}\x1b[0m\n  at main (launcher.js:12:3)\n  Profile loaded: /game/user settings.ini\n`)
  // 切分落在驱动目录的 UTF-8 字符中间；完整语法仍应识别。
  const split = text.indexOf(Buffer.from('驱')) + 1
  source.chunk(text.subarray(0, split)); source.chunk(text.subarray(split))
  source.chunk(Buffer.from('\x1b]8;;https://terminal.invalid\nterminal payload\n\x07\n'))
  source.chunk(Buffer.from([0, 1, 2, 10, 0xff, 10, 0xff, 0xff, 0xff, 0xff, 10]))
  source.chunk(Buffer.alloc(8192, 120)); source.chunk(Buffer.from('\nlast partial'))
  // EOF 只发布未完尾行，不能把超长内容残余作为下一条新事件。
  source.finish()
  assert.equal(sink.records[0].message, driver)
  assert.equal(sink.records[0].stack, '  at main (launcher.js:12:3)')
  assert.deepEqual(sink.records.slice(1).map(row => row.message), ['  Profile loaded: /game/user settings.ini', '�', 'last partial'])
  assert.equal(sink.discarded, 6)
})

// 调试器可能在异常之后另起报告；读者不应把跨流帧附给该异常。
test('WineDbg 保留可见栈帧，不与另一管道拼接，显示坏帧已舍弃', () => {
  const sink = receiver()
  const stdout = lineCapture('application.stdout', sink), stderr = lineCapture('application.stderr', sink)
  stderr.chunk(Buffer.from('wine: Unhandled page fault\nRegister dump:\n'))
  stdout.chunk(Buffer.from('Backtrace:\n=>0 0x121c in safe.dll (+0x121c)\n  1 0x2222 in /home/player/private.dll\n'))
  stdout.chunk(Buffer.from('  2 0x3333 in engine!RenderFrame\n  3 0x4444 in other.dll\n  4 0x5555 invalid\x01frame\n'))
  stdout.chunk(Buffer.from('  5 0x6666 ' + 'x'.repeat(2048) + '\n'))
  stderr.finish(); stdout.finish()
  const fault = sink.records.find(record => record.event === 'runtime_crash')
  const stack = sink.records.find(record => record.event === 'stack_reported')
  assert.equal(fault.stack, undefined)
  assert.equal(stack.fields.stream, 'application.stdout')
  assert.equal(stack.stack,
    '=>0 0x121c in safe.dll (+0x121c)\n  1 0x2222 in /home/player/private.dll\n  2 0x3333 in engine!RenderFrame\n  3 0x4444 in other.dll\n[DISCARDED]\n[DISCARDED]')
})

test('真实子进程的管道和重定向文件同会话交付；退出信号不由文本决定', async t => {
  const root = await fixtureDirectory(t, 'child')
  const { frames, out } = protocolReceiver()
  const plan = nativePlan(root)
  plan.windowsArgv = ['game.exe']
  // 配置旧值与实际环境不同，快照应记录真正交付子进程的值。
  plan.config.launch.env.push({ key: 'DXVK_ASYNC', value: '1' }, { key: 'GAME_API_KEY', value: 'stale-config-value' })
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', DXVK_ASYNC: '1', GAME_API_KEY: 'merged-opaque-value' })
  const d = await diagnostics(plan, {}, { version: 'merged-opaque-value' }, out)
  assert.equal(d.env.GAME_API_KEY, 'merged-opaque-value')
  // 子进程故意回报不同入口名；比对不是读取配置再声称匹配。
  const commandHeader = "Command: ['other.exe', '--token=fixture-file-option']"
  const fileLine = 'Proton: Error: unable to use parent for game drive, /mnt/games'
  const log = protonStart + commandHeader + '\n' + protonEnd + fileLine + '\n'
  const loader = 'INFO | DRIVER: loading /usr/share/vulkan/icd.d/radeon_icd.x86_64.json'
  const lines = `tail\n${loader}\n00a1:info:vkd3d_get_vk_version: vkd3d-proton - applicationVersion: 2.14.1.\n` +
    'Proton: previous stale-config-value\nProton: current merged-opaque-value\n' +
    '[Vulkan Loader] INFO: Opening /usr/share/vulkan/merged-opaque-value.json\n' +
    'Proton: Command: untrusted-command-header\nProton: Environment: BAD_CONFIG=untrusted-env-header\n' +
    'Backtrace:\n=>0 0x121c in one.dll\n  1 0x1111 in two.dll\n'
  // 输出先超过常见管道容量，确保监督器在等待退出期间仍持续排空。
  const child = spawn(process.execPath, ['-e', outputFixture(log, lines)], { cwd: root, env: d.env, stdio: ['ignore', 'pipe', 'pipe'] })
  assert.equal(await processStatus(child, d), 'SIGTERM')
  // 只有系统信号生成退出控制帧；子进程写的同名 JSON 仍是应用消息。
  assert.deepEqual(frames.filter(r => r.kind === 'exit'), [{ kind: 'exit', code: null, signal: 15 }])
  assert.equal(frames.find(r => r.kind === 'start').pid, child.pid)
  assert.equal(frames.find(r => r.kind === 'start').fields.applicationVersion, 'merged-opaque-value')
  const fake = frames.find(r => r.kind === 'record' && r.event?.module === 'application.stdout').event
  assert.deepEqual([fake.event, fake.message, fake.rawMessage], ['output', '{"kind":"exit","code":0}', undefined])
  assert.ok(frames.some(r => r.event?.module === 'application.stderr' && r.event.level === 'UNKNOWN' && r.event.message === 'tail'))
  assert.ok(frames.some(r => r.event?.message === loader))
  const proton = frames.filter(r => r.event?.module === 'runtime.proton').map(r => r.event)
  assert.deepEqual(proton.filter(r => r.fields.stream === 'application.stderr').map(r => r.message), [
    'Proton: previous stale-config-value', 'Proton: current merged-opaque-value',
    'Proton: Command: untrusted-command-header', 'Proton: Environment: BAD_CONFIG=untrusted-env-header',
  ])
  assert.deepEqual(proton.filter(r => r.fields.stream === 'runtime.proton').map(r => [r.message, r.level]), [[fileLine, 'ERROR']])
  const envPage = frames.find(r => r.kind === 'launch' && r.event.message.includes('GAME_API_KEY=')).event.message
  assert.match(envPage, /GAME_API_KEY="merged-opaque-value"/)
  assert.doesNotMatch(envPage, /stale-config-value/)
  const { fields } = frames.find(r => r.event?.module === 'graphics.vkd3d').event
  assert.deepEqual([fields.reportedVersion, fields.wineThreadId], ['2.14.1', '00a1'])
  assert.equal(frames.find(r => r.event?.event === 'stack_reported').event.stack, '=>0 0x121c in one.dll\n  1 0x1111 in two.dll')
  const reports = frames.filter(r => r.event?.event === 'proton_report' && r.event.fields.item !== 'build')
  assert.deepEqual(reports.map(({ event }) => [event.message, event.cause, event.fields]), [
    ['Proton 启动自报：command different', commandHeader, { item: 'command', comparison: 'different' }],
  ])
  // counts 必须等到文件与两个管道的证据交付之后才出现。
  const final = frames.at(-1)
  assert.equal(final.kind, 'counts')
  assert.deepEqual(final.sources, { proton: 'collected' })
  assert.deepEqual(final.pipeEof, { stdout: true, stderr: true })
  assert.ok(final.discarded >= 1)
})

test('普通非零退出没有原生原因或栈时不伪造证据', async () => {
  const { frames, out } = protocolReceiver()
  const d = await diagnostics(nativePlan(process.cwd()), {}, null, out)
  // 非零状态来自系统，文本本身没有可识别的故障。
  const child = spawn(process.execPath, ['-e', 'process.exitCode = 3; process.stderr.end("ordinary exit\\n")'], { stdio: ['ignore', 'pipe', 'pipe'] })
  assert.equal(await processStatus(child, d), 3)
  assert.equal(frames.find(r => r.kind === 'exit').code, 3)
  const { event } = frames.find(r => r.event?.module === 'application.stderr')
  assert.deepEqual([event.event, event.level, event.message], ['output', 'UNKNOWN', 'ordinary exit'])
  assert.ok(frames.every(r => !r.event?.stack && r.event?.event !== 'runtime_crash'))
})

test('只读本次固定重定向的新增数据，不读旧文件、硬件或链接目标', async t => {
  const root = await fixtureDirectory(t, 'output')
  const plan = nativePlan(root), sink = receiver(), path = join(root, 'gstreamer.log')
  plan.env.GST_DEBUG_FILE = path
  // 已有文件可能有其他运行的尾行，追加的首个分隔符不能解锁旧正文。
  await fixtureFile(path, 'old bytes without delimiter')
  const finish = await redirectedFiles(plan, sink)
  await fixtureFile(path, '\nnow visible\n', { flag: 'a' })
  assert.deepEqual(await finish(), { gstreamer: 'collected' })
  assert.deepEqual(sink.records.map(r => [r.module, r.message]), [['runtime.gstreamer', 'now visible']])
  // 替换成同目录链接也不能让采集跨进目标；受保护的是 inode，不只是后缀。
  await rm(path); await symlink(join(root, 'secret-file'), path); await fixtureFile(join(root, 'secret-file'), 'not for diagnostics')
  const stop = await redirectedFiles(plan, sink)
  assert.deepEqual(await stop(), { gstreamer: 'unsupportedPath' })
  // 同用户的普通文件仍可能通过硬链接指向另一份私有正文。
  await rm(path); await link(join(root, 'secret-file'), path)
  assert.deepEqual(await (await redirectedFiles(plan, sink))(), { gstreamer: 'unsupportedPath' })
  assert.equal(sink.records.length, 1)
})

test('轮换先排空旧句柄；旧末尾 LF 不吞掉第一条完整追加行', async t => {
  const root = await fixtureDirectory(t, 'rotation')
  const plan = nativePlan(root), sink = receiver(), path = join(root, 'gstreamer.log')
  plan.env.GST_DEBUG_FILE = path
  await fixtureFile(path, 'old run\n')
  const finish = await redirectedFiles(plan, sink)
  await fixtureFile(path, 'first append\nBacktrace:\n=>0 0x1111 in old.dll\n', { flag: 'a' })
  await retireFile(path, join(root, 'retired.log'))
  await fixtureFile(path, '  1 0x2222 in new.dll\n')
  assert.deepEqual(await finish(), { gstreamer: 'collected' })
  // 旧句柄累积的栈不吸收来自替换 inode 的帧。
  assert.deepEqual(sink.records.map(r => [r.message, r.stack]), [
    ['first append', undefined], ['Backtrace:', '=>0 0x1111 in old.dll'], ['Backtrace:', '  1 0x2222 in new.dll'],
  ])
})

const protonStart = '======================\nProton: 1730000000 proton-9.0-4\n'
const protonEnd = '======================\n'

test('本次 Proton 聚合保留头部正文和比对结果；超额保留首次开头和文件尾', async t => {
  const root = await fixtureDirectory(t, 'proton')
  const external = await fixtureDirectory(t, 'external')
  const plan = nativePlan(root), sink = receiver(), path = join(root, 'steam-42.log')
  // 真实 Python repr 形式将引号、反斜杠、控制字符和空参数保留为值。
  const windowsArgv = [String.raw`Z:\game path\launcher.exe`, '', 'quote\' " slash\\ line\n😀', '--token=fixture-command-value']
  const command = String.raw`['Z:\\game path\\launcher.exe', "", 'quote\' " slash\\ line\n\U0001f600', '--token=fixture-command-value']`
  plan.windowsArgv = windowsArgv
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', WINEDEBUG: 'fixture-wine-debug',
    WINEDLLOVERRIDES: 'other-value', VKD3D_LOG_FILE: 'vkd3d.log', GST_DEBUG_FILE: join(external, 'gstreamer.log') })
  // 文件名合法也不能授权读取游戏目录和已锁 Prefix 之外的内容。
  await fixtureFile(plan.env.GST_DEBUG_FILE, 'outside private file\n')
  const finish = await redirectedFiles(plan, sink)
  // 首次读取预算不足，仍应收到前部版本与最后错误。
  await fixtureFile(path, protonStart + `SteamGameId: 42\nCommand: ${command}\nOptions: unused-option\n` +
    "Command: ['ignored-duplicate.exe']\nEffective WINEDEBUG: fixture-wine-debug\n" +
    'Effective WINEDEBUG: ignored-duplicate-debug\nEffective WINEDLLOVERRIDES: fixture-dll-override\n' + protonEnd +
    'info:  DXVK: v3.1.1\n' + 'x'.repeat(96 * 1024) + '\nProton: Error: late failure\n')
  assert.deepEqual(await finish(), { proton: 'collected', vkd3d: 'notGenerated', gstreamer: 'unsupportedPath' })
  const reports = sink.records.filter(r => r.event === 'proton_report')
  assert.deepEqual(reports.map(r => [r.message, r.cause, r.fields]), [
    ['Proton: 1730000000 proton-9.0-4', undefined, { item: 'build', reportedBuild: '1730000000 proton-9.0-4' }],
    ['Proton 启动自报：command match', `Command: ${command}`, { item: 'command', comparison: 'match' }],
    ['Proton 启动自报：WINEDEBUG match', 'Effective WINEDEBUG: fixture-wine-debug', { item: 'WINEDEBUG', comparison: 'match' }],
    ['Proton 启动自报：WINEDLLOVERRIDES different', 'Effective WINEDLLOVERRIDES: fixture-dll-override', { item: 'WINEDLLOVERRIDES', comparison: 'different' }],
  ])
  // 重复或未识别的头部行也可查看原文，但不能生成新的比对结果。
  assert.deepEqual(sink.records.filter(r => r.module === 'application.native').map(r => r.message), [
    protonEnd.trimEnd(), 'SteamGameId: 42', 'Options: unused-option', "Command: ['ignored-duplicate.exe']",
    'Effective WINEDEBUG: ignored-duplicate-debug', protonEnd.trimEnd(),
  ])
  assert.ok(sink.records.some(r => r.fields.reportedVersion === '3.1.1' && r.fields.stream === 'runtime.proton'))
  assert.ok(sink.records.some(r => r.module === 'runtime.proton' && r.level === 'ERROR' && r.message === 'Proton: Error: late failure'))
  assert.equal(sink.incomplete, true)
  assert.equal(sink.discarded, 0, '任意字节区段的缺口不能被计作一条记录')
  assert.ok(sink.records.every(record => !record.message.includes('outside private file')), '不得采集授权目录外的正文')
})

test('Proton 头部 EOF 尾行原样显示，比对结果仍为未知', async t => {
  const root = await fixtureDirectory(t, 'proton-eof')
  // EOF 不是完整的换行边界，不能声称比对成功。
  const plan = nativePlan(root), sink = receiver()
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', WINEDEBUG: 'token=fixture-eof' })
  const finish = await redirectedFiles(plan, sink)
  const message = 'Effective WINEDEBUG: token=fixture-eof'
  await fixtureFile(join(root, 'steam-42.log'), protonStart + message)
  assert.deepEqual(await finish(), { proton: 'collected' })
  assert.deepEqual(sink.records.at(-1), {
    module: 'runtime.proton.launch', event: 'proton_report', level: 'INFO', message: 'Proton 启动自报：WINEDEBUG unknown',
    cause: message, fields: { item: 'WINEDEBUG', comparison: 'unknown' },
  })
})

test('同 inode 重写不回读旧区段；观察到归零后允许新头部', async t => {
  const root = await fixtureDirectory(t, 'generation')
  const plan = nativePlan(root), path = join(root, 'steam-42.log')
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', GST_DEBUG_FILE: 'gstreamer.log' })
  plan.windowsArgv = ['game.exe']
  const ambiguous = receiver()
  await fixtureFile(path, 'old run\n')
  const first = await redirectedFiles(plan, ambiguous)
  await fixtureFile(path, protonStart + "Command: ['game.exe']\n" + protonEnd + 'must not import\n')
  assert.deepEqual(await first(), { proton: 'generationUnknown', gstreamer: 'notGenerated' })
  assert.deepEqual(ambiguous.records, [])

  // 同一文件只在实际轮询读到零字节时恢复信任文件开头。
  const fresh = receiver(), second = await redirectedFiles(plan, fresh)
  await truncate(path, 0)
  await fixtureFile(join(root, 'gstreamer.log'), 'sample completed\n')
  // 一个轮询会先检查 Proton，再发布 GStreamer 标记。
  for (let i = 0; i < 80 && !fresh.records.length; i++) await delay(25)
  const observed = fresh.records.some(r => r.module === 'runtime.gstreamer' && r.message === 'sample completed')
  // 正文里的第二份命令不是头部，也不能覆写无法比较的结果。
  await fixtureFile(path, protonStart + "Command: ['unterminated]\n" + protonEnd +
    "Command: ['game.exe']\nEffective WINEDEBUG: fixture-outside-header\nProton: Warning: real output\n")
  assert.deepEqual(await second(), { proton: 'collected', gstreamer: 'collected' })
  assert.equal(observed, true)
  assert.deepEqual(fresh.records.filter(r => r.event === 'proton_report' && r.fields.item === 'command').map(r => [r.message, r.cause, r.fields]), [
    ['Proton 启动自报：command unknown', "Command: ['unterminated]", { item: 'command', comparison: 'unknown' }],
  ])
  assert.ok(fresh.records.some(r => r.level === 'WARN' && r.message === 'Proton: Warning: real output'))
  const body = fresh.records.filter(r => r.module === 'application.native' && r.event === 'output')
  assert.deepEqual(body.map(r => r.message), [
    protonEnd.trimEnd(), protonEnd.trimEnd(), "Command: ['game.exe']", 'Effective WINEDEBUG: fixture-outside-header',
  ])
})

test('长期 TRACE 不自动开启昂贵原生追踪；保存的用户配置优先', async t => {
  const root = await fixtureDirectory(t, 'options')
  // 这里只验证设置合成，不把测试脚本的存在宣称为安装了 Proton。
  await fixtureFile(join(root, 'proton'), 'WINEDEBUG DXVK_LOG_LEVEL')
  const plan = nativePlan(root)
  plan.proton = {}; Object.assign(plan.files, { proton: root, graphics: {} })
  plan.config.runtime = { mode: 'proton', proton: { disableD3d12: true },
    dxvk: { version: 'bundled' }, vkd3d: { version: 'bundled' } }
  const settings = { 'runtime.wine': 'INFO', 'runtime.wine.seh': 'TRACE', 'graphics.dxvk': 'TRACE', 'graphics.vkd3d': 'INFO' }
  const { env } = await nativeSettings(plan, settings)
  assert.doesNotMatch(env.WINEDEBUG, /trace\+/)
  assert.match(env.WINEDEBUG, /fixme\+seh/)
  assert.equal(env.DXVK_LOG_LEVEL, 'debug')
  assert.equal(env.VKD3D_DEBUG, undefined)
  // 游戏手动设置优先级高于任何专项预设。
  plan.env.WINEDEBUG = 'trace+seh'; plan.config.launch.env.push({ key: 'WINEDEBUG', value: 'trace+seh' })
  assert.equal((await nativeSettings(plan, settings)).env.WINEDEBUG, 'trace+seh')
})
