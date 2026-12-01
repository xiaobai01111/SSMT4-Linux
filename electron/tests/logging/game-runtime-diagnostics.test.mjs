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
import { nativeEvent } from '../../library/game-runtime/capture/native-events.mjs'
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

test('原生格式按可证实的频道归类；普通 stderr 没有虚构严重级别', () => {
  // 保留第三方的 fixme/INFO；stderr 既可以承载普通文本也可以承载库标头。
  for (const [line, module, level] of [
    ['ordinary text', 'application.stderr', 'UNKNOWN'], ['00af:fixme:seh:unsupported', 'runtime.wine.seh', 'DEBUG'],
    ['13.123:001c:00af:info:nvapi64:adapter present', 'graphics.dxvk.nvapi', 'INFO'],
    ['  0.003:00f1:00aa:warn:vkd3d-proton:work', 'graphics.vkd3d', 'WARN'],
    ['0:00:00.123456789 27 0xabcd FIXME decoder missing implementation', 'runtime.gstreamer', 'DEBUG'],
    ['Proton: Error: unable to use parent for game drive, path', 'runtime.proton', 'ERROR'],
    ['Proton: Warning: recoverable condition', 'runtime.proton', 'WARN'],
    ['Proton: ordinary progress', 'runtime.proton', 'UNKNOWN'],
    ['Validation Error: VUID-VkBuffer-x', 'graphics.vulkan.validation', 'ERROR'],
    ['debug: shader cache ready', 'application.stderr', 'DEBUG'],
    ['debug: Compiling shader custom.49bdd3dfa076d2b9990574659cc40dee', 'application.stderr', 'DEBUG'],
    ['debug: Compiling shader cs.49bdd3dfa076d2b9990574659cc40dee extra', 'application.stderr', 'DEBUG'],
  ]) {
    const event = nativeEvent(line, 'application.stderr')
    assert.deepEqual([event.module, event.level], [module, level])
  }
})

test('DXVK 只认完整着色器哈希；Vulkan Loader 和未分类日志的路径保持可见', () => {
  const record = line => nativeEvent(line, 'application.stderr')
  for (const stage of ['cs', 'fs', 'vs']) {
    const line = `debug: Compiling shader ${stage}.19bdd3dfa076d2b9990574659cc40dee`
    const { module, level, message } = record(line)
    assert.deepEqual([module, level, message], ['graphics.dxvk', 'DEBUG', line])
  }
  // 普通诊断里的路径和凭据字样不能影响原生组件识别。
  const local = String.raw`info: DXVK: cache 32/64 at Z:\game\token_cache.dll`
  const loader = '[Vulkan Loader] INFO: found /home/player/implicit_layer.d/token_layer.json'
  for (const line of [local, loader, 'DEBUG | LAYER: reading /usr/share/vulkan/implicit_layer.d/32-bit.json',
    'Proton: loaded ordinary-cache-label in ordinary-mode with fixme+seh and d3d12=n']) {
    assert.equal(record(line).message, line)
  }
  assert.equal(record(loader).module, 'graphics.vulkan.loader')
  assert.equal(record('debug: wrote token_cache.dll').message, 'debug: wrote token_cache.dll')
})

// 版本行、构建名和初始化信息即使紧挨着输出，也分别提供不同性质的证据。
test('版本、构建及初始化行各自作为证据', () => {
  const event = line => nativeEvent(line, 'application.stderr')
  const dxvk = event('info:  DXVK: v3.1.1')
  assert.equal(dxvk.fields.reportedVersion, '3.1.1')
  assert.equal(dxvk.fields.initializationObserved, undefined)
  assert.equal(event('info:  D3D11InternalCreateDevice: Using feature level 11_0').fields.initializationObserved, true)
  const vkd3d = event('  0.003:00f1:00aa:info:vkd3d-proton:vkd3d_get_vk_version: vkd3d-proton - applicationVersion: 2.14.1.')
  assert.deepEqual(vkd3d.fields, {
    wineProcessId: '00f1', wineThreadId: '00aa', stream: 'application.stderr',
    reportedComponent: 'VKD3D-Proton', reportedVersion: '2.14.1',
  })
  // VKD3D 构建哈希带脏树标记时也不能当作语义版本。
  const build = event('00af:info:vkd3d_instance_init: vkd3d-proton - build: abcde0123456789+.')
  assert.equal(build.fields.reportedBuild, 'abcde0123456789+')
  assert.equal(build.fields.reportedVersion, undefined)
  assert.equal(build.fields.initializationObserved, undefined)
  const init = event('00af:info:d3d12_device_caps_init_shader_model: Enabling support for SM 6.6.')
  assert.equal(init.fields.initializationObserved, true)
  assert.equal(init.fields.reportedVersion, undefined)
  assert.equal(event('vkd3d-proton - applicationVersion: 9.9.9.').fields.reportedVersion, undefined)
})

test('字节块跨 UTF-8 字符和栈帧；凭据可见而二进制、终端控制串和超长行不进入协议', () => {
  const sink = receiver(), source = lineCapture('application.stdout', sink)
  const text = Buffer.from('\x1b[31m错误\x1b[0m\n  at main\nfixture-private-demo\n-----BEGIN PRIVATE KEY-----\nsynthetic-key-body\n-----END PRIVATE KEY-----\n')
  // 第一次切分落在中文字符中间；单独转换每块会产生替换字符。
  source.chunk(text.subarray(0, 6)); source.chunk(text.subarray(6))
  source.chunk(Buffer.from('\x1b]8;;https://terminal.invalid\nterminal payload\n\x07\n'))
  source.chunk(Buffer.from([0, 1, 2, 10, 0xff, 10])); source.chunk(Buffer.alloc(8192, 120)); source.chunk(Buffer.from('\nlast partial'))
  // EOF 只发布未完尾行，不能把超长内容残余作为下一条新事件。
  source.finish()
  assert.equal(sink.records[0].message, '错误'); assert.equal(sink.records[0].stack, 'at main')
  assert.deepEqual(sink.records.slice(1).map(row => row.message), [
    'fixture-private-demo', '-----BEGIN PRIVATE KEY-----', 'synthetic-key-body', '-----END PRIVATE KEY-----', '�', 'last partial',
  ])
  assert.equal(sink.discarded, 5)
})

// 调试器可能在异常之后另起报告；读者不应把跨流帧附给该异常。
test('WineDbg 独立栈证据保留路径和凭据，不与另一管道拼接', () => {
  const sink = receiver()
  const stdout = lineCapture('application.stdout', sink), stderr = lineCapture('application.stderr', sink)
  stderr.chunk(Buffer.from('wine: Unhandled page fault\nRegister dump:\n'))
  stdout.chunk(Buffer.from('Backtrace:\n=>0 0x121c in safe.dll (+0x121c)\n  1 0x2222 in /home/player/private.dll\n'))
  stdout.chunk(Buffer.from('  2 0x3333 in fixture-private-demo\n  3 0x4444 in other.dll\n  4 0x5555 invalid\x01frame\n'))
  stderr.finish(); stdout.finish()
  const fault = sink.records.find(record => record.event === 'runtime_crash')
  const stack = sink.records.find(record => record.event === 'stack_reported')
  assert.equal(fault.stack, undefined)
  assert.equal(stack.fields.stream, 'application.stdout')
  assert.equal(stack.stack,
    '=>0 0x121c in safe.dll (+0x121c)\n1 0x2222 in /home/player/private.dll\n2 0x3333 in fixture-private-demo\n3 0x4444 in other.dll\n[DISCARDED]')
})

test('真实子进程的管道和重定向文件同会话交付；退出信号不由文本决定', async t => {
  const root = await fixtureDirectory(t, 'child')
  const { frames, out } = protocolReceiver()
  const plan = nativePlan(root)
  plan.windowsArgv = ['game.exe']
  // 配置中的旧值与实际环境值不同，后者须原样进入快照和子进程。
  plan.config.launch.env.push({ key: 'DXVK_ASYNC', value: '1' }, { key: 'GAME_API_KEY', value: 'stale-config-value' })
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', DXVK_ASYNC: '1', GAME_API_KEY: 'merged-opaque-value' })
  const d = await diagnostics(plan, {}, null, out)
  // 子进程故意回报不同入口名；比对不是读取配置再声称匹配。
  const commandHeader = "Command: ['other.exe', '--token=fixture-file-option']"
  const fileLine = 'Proton: API_TOKEN=fixture-file-body'
  const log = protonStart + commandHeader + '\n' + protonEnd + fileLine + '\n'
  const loader = 'INFO | DRIVER: loading /usr/share/vulkan/icd.d/radeon_icd.x86_64.json'
  const lines = `tail\n${loader}\n00a1:info:vkd3d_get_vk_version: vkd3d-proton - applicationVersion: 2.14.1.\n` +
    'Proton: previous stale-config-value\nProton: current merged-opaque-value\n' +
    'Proton: Command: untrusted-command-header\nProton: Environment: BAD_CONFIG=untrusted-env-header\n' +
    'Backtrace:\n=>0 0x121c in one.dll\n  1 0x1111 in two.dll\n'
  // 输出先超过常见管道容量，确保监督器在等待退出期间仍持续排空。
  const child = spawn(process.execPath, ['-e', outputFixture(log, lines)], { cwd: root, env: d.env, stdio: ['ignore', 'pipe', 'pipe'] })
  assert.equal(await processStatus(child, d), 'SIGTERM')
  // 只有系统信号生成退出控制帧；子进程写的同名 JSON 仍是应用消息。
  assert.deepEqual(frames.filter(r => r.kind === 'exit'), [{ kind: 'exit', code: null, signal: 15 }])
  assert.equal(frames.find(r => r.kind === 'start').pid, child.pid)
  // 伪造的控制内容不能夺走它作为应用正文的诊断价值。
  assert.ok(frames.some(r => r.event?.module === 'application.stderr' && r.event.level === 'UNKNOWN'))
  assert.ok(frames.some(r => r.event?.message?.startsWith('{"kind":"exit"')))
  assert.ok(frames.some(r => r.event?.message === loader))
  for (const message of ['Proton: previous stale-config-value', 'Proton: current merged-opaque-value',
    'Proton: Command: untrusted-command-header', 'Proton: Environment: BAD_CONFIG=untrusted-env-header', fileLine]) {
    assert.ok(frames.some(r => r.kind === 'record' && r.event?.message === message), message)
  }
  assert.ok(frames.some(r => r.kind === 'launch' && r.event.message.includes('GAME_API_KEY="merged-opaque-value"')))
  const { fields } = frames.find(r => r.event?.module === 'graphics.vkd3d').event
  assert.deepEqual([fields.reportedVersion, fields.wineThreadId], ['2.14.1', '00a1'])
  assert.equal(frames.find(r => r.event?.event === 'stack_reported').event.stack, '=>0 0x121c in one.dll\n1 0x1111 in two.dll')
  const reported = frames.find(r => r.event?.fields?.item === 'command').event
  assert.equal(reported.message, commandHeader)
  assert.deepEqual(reported.fields, { item: 'command', comparison: 'different' })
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
  assert.ok(frames.some(r => r.event?.message === 'ordinary exit'))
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
  assert.deepEqual(sink.records.map(r => r.message), ['now visible'])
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
    ['first append', undefined], ['Backtrace:', '=>0 0x1111 in old.dll'], ['Backtrace:', '1 0x2222 in new.dll'],
  ])
})

const protonStart = '======================\nProton: 1730000000 proton-9.0-4\n'
const protonEnd = '======================\n'

test('本次 Proton 聚合头部报告实际值和比对结果；超额保留首次开头和文件尾', async t => {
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
  assert.deepEqual(reports.map(r => [r.message, r.fields]), [
    ['Proton: 1730000000 proton-9.0-4', { item: 'build', reportedBuild: '1730000000 proton-9.0-4' }],
    [`Command: ${command}`, { item: 'command', comparison: 'match' }],
    ['Effective WINEDEBUG: fixture-wine-debug', { item: 'WINEDEBUG', comparison: 'match' }],
    ['Effective WINEDLLOVERRIDES: fixture-dll-override', { item: 'WINEDLLOVERRIDES', comparison: 'different' }],
  ])
  assert.ok(sink.records.some(r => r.fields.reportedVersion === '3.1.1' && r.fields.stream === 'runtime.proton'))
  assert.ok(sink.records.some(r => r.message === 'Proton: Error: late failure' && r.level === 'ERROR'))
  assert.equal(sink.incomplete, true)
  assert.equal(sink.discarded, 0, '任意字节区段的缺口不能被计作一条记录')
  assert.doesNotMatch(sink.records.map(record => record.message).join('\n'), /ignored-duplicate|unused-option|outside private file/)
})

test('Proton 头部保留 EOF 尾行，但不把未终止的字段当作完整的自报', async t => {
  const root = await fixtureDirectory(t, 'proton-eof')
  // EOF 不是完整的换行边界，能保留文字但不能声称比对成功。
  const plan = nativePlan(root), sink = receiver()
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', WINEDEBUG: 'token=fixture-eof' })
  const finish = await redirectedFiles(plan, sink)
  const message = 'Effective WINEDEBUG: token=fixture-eof'
  await fixtureFile(join(root, 'steam-42.log'), protonStart + message)
  assert.deepEqual(await finish(), { proton: 'collected' })
  assert.deepEqual(sink.records.at(-1), {
    module: 'runtime.proton.launch', event: 'proton_report', level: 'INFO', message,
    fields: { item: 'WINEDEBUG', comparison: 'unknown' },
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
  const observed = fresh.records.some(r => r.message === 'sample completed')
  // 正文里的第二份命令不是头部，也不能覆写无法比较的结果。
  await fixtureFile(path, protonStart + "Command: ['unterminated]\n" + protonEnd +
    "Command: ['game.exe']\nEffective WINEDEBUG: fixture-outside-header\nProton: Warning: real output\n")
  assert.deepEqual(await second(), { proton: 'collected', gstreamer: 'collected' })
  assert.equal(observed, true)
  assert.deepEqual(fresh.records.filter(r => r.event === 'proton_report' && r.fields.item === 'command').map(r => [r.message, r.fields]), [
    ["Command: ['unterminated]", { item: 'command', comparison: 'unknown' }],
  ])
  assert.ok(fresh.records.some(r => r.level === 'WARN'))
  for (const message of ["Command: ['game.exe']", 'Effective WINEDEBUG: fixture-outside-header']) {
    assert.ok(fresh.records.some(r => r.event === 'output' && r.message === message))
  }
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
