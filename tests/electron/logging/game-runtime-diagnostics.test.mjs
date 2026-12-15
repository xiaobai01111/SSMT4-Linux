import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { captureFrames } from '../fixtures/runtime.mjs'

// 头尾分隔符用于校验不同来源的日志不会被当成同一个 Proton 头部。
const protonStart = '======================\nProton: 1730000000 proton-9.0-4\n'
const protonEnd = '======================\n'

// 每次运行拥有独立目录；采集器不可能遇到其他测试留下的聚合文件。
async function fixtureDirectory(t, label) {
  const root = await mkdtemp(join(tmpdir(), `runtime-${label}-`))
  t.after(() => rm(root, { recursive: true, force: true }))
  return root
}

function outputFixture(log, lines) {
  // 由独立子进程实际生成文件和两条管道；stdout 的 JSON 不拥有协议权限。
  return `try {
    require('node:fs').writeFileSync('steam-42.log', ${JSON.stringify(log)});
    process.stderr.write('child=' + process.pid + '\\n');
    if (process.env.GAME_API_KEY !== 'merged-opaque-value') throw new Error('错误的环境值')
    process.stdout.write('{"kind":"exit","code":0}\\n');
    process.stderr.write(${JSON.stringify(lines)});
    process.stdout.write('x'.repeat(128 * 1024) + '\\n', () => process.kill(process.pid, 'SIGTERM'));
  } catch (cause) { throw new Error('无法写入子进程输出夹具', { cause }); }`
}

function nativePlan(cwd) {
  return { config: { runtime: { mode: 'native' }, launch: { env: [] } }, env: {},
    command: [process.execPath], commandRole: 'application', files: { executable: process.execPath, cwd } }
}

test('真实子进程的管道和重定向文件同会话交付；退出信号不由文本决定', async t => {
  const root = await fixtureDirectory(t, 'child')
  const plan = nativePlan(root)
  plan.windowsArgv = ['game.exe']
  // 配置旧值与实际环境不同，快照应记录真正交付子进程的值。
  plan.config.launch.env.push({ key: 'DXVK_ASYNC', value: '1' }, { key: 'GAME_API_KEY', value: 'stale-config-value' })
  Object.assign(plan.env, { GAMEID: 'umu-42', PROTON_LOG: '1', PROTON_LOG_DIR: '.', DXVK_ASYNC: '1', GAME_API_KEY: 'merged-opaque-value' })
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
  plan.command.push('-e', outputFixture(log, lines))
  const frames = await captureFrames(plan, {}, { version: 'merged-opaque-value' })
  // 只有系统信号生成退出控制帧；子进程写的同名 JSON 仍是应用消息。
  assert.deepEqual(frames.filter(r => r.kind === 'exit'), [{ kind: 'exit', code: null, signal: 15 }])
  assert.equal(frames.find(r => r.kind === 'start').pid, Number(frames.find(r => r.event?.message.startsWith('child='))?.event.message.slice(6)))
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
  const plan = nativePlan(process.cwd())
  // 非零状态来自系统，文本本身没有可识别的故障。
  plan.command.push('-e', 'process.exitCode = 3; process.stderr.end("ordinary exit\\n")')
  const frames = await captureFrames(plan, {})
  assert.equal(frames.find(r => r.kind === 'exit').code, 3)
  const { event } = frames.find(r => r.event?.module === 'application.stderr')
  assert.deepEqual([event.event, event.level, event.message], ['output', 'UNKNOWN', 'ordinary exit'])
  assert.ok(frames.every(r => !r.event?.stack && r.event?.event !== 'runtime_crash'))
})
