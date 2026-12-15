import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import { launchEnvironment } from '../fixtures/environment.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { fixtureFile, fixtureWorkspace } from './game-runtime-files.mjs'

const temporary = t => fixtureWorkspace(t, 'ssmt4-runtime-')

test('旧版配置补齐缺省值，原生模式只读取共同选项', () => {
  // 旧档与原生配置使用同一入口，避免补默认值时带入 Wine 选项。
  const windows = readLaunchRequest({ runtime: { proton: { windows: '7' } } })
  assert.equal(windows.runtime.proton.windows, '7')
  assert.equal(windows.runtime.dxvk.version, 'auto')
  assert.equal(windows.launch.migotoMode, 'dx11')
  assert.equal(readLaunchRequest({ launch: { migotoMode: 'dx12' } }).launch.migotoMode, 'dx12')
  assert.equal(readLaunchRequest({ launch: { migotoMode: 'zzmidx12' } }).launch.migotoMode, 'zzmidx12')
  assert.equal(readLaunchRequest({ launch: { migotoMode: 'wwmi-dx12' } }).launch.migotoMode, 'wwmi-dx12')
  assert.throws(() => readLaunchRequest({ launch: { migotoMode: 'auto' } }), /配置无效/)
  const native = readLaunchRequest({ runtime: { mode: 'native', steamAppId: '42', proton: null } })
  // 原生运行保留 App ID，兼容层的旧字段不会变成环境变量。
  const { env } = launchEnvironment({ config: native }, {}, { SSMT4_RUNTIME_NODE: '/host' })
  assert.deepEqual(env, { SteamAppId: '42', SteamGameId: '42' })
  assert.throws(() => readLaunchRequest({ runtime: { mode: 'unknown' } }), /配置无效/)
})

test('Steam Deck 环境只来自已接受的回执，保留显式游戏配置', () => {
  const config = readLaunchRequest({ launch: { env: [{ key: 'SteamOS', value: '0' }] } })
  const inherited = { STEAMDECK: 'host' }
  const accepted = launchEnvironment({ config, target: { steamDeck: true } }, {}, inherited)
  assert.deepEqual([accepted.env.STEAMDECK, accepted.env.SteamOS], ['1', '0'])
  const ordinary = launchEnvironment({ config: readLaunchRequest({}) }, {}, inherited)
  assert.deepEqual([ordinary.env.STEAMDECK, ordinary.env.SteamOS], ['host', undefined])
})

test('合成 Proton、DXVK、VKD3D 参数并保留字面启动参数', () => {
  const config = readLaunchRequest({
    runtime: { steamAppId: '42', proton: { fsync: false, log: true }, dxvk: { maxFps: 60, vsync: 'off' },
      vkd3d: { dxr: 'off', config: 'dxr,single_queue', featureLevel: '12_0' } },
    launch: { env: [{ key: 'PROTON_LOG', value: '0' }] },
  })
  const files = { prefix: '/Game/Foo/Prefix', proton: '/GE-Proton' }
  const { env, envProvenance } = launchEnvironment({ config }, files, {})
  assert.equal(env.PROTON_NO_FSYNC, '1')
  assert.equal(env.PROTON_LOG, '0')
  assert.equal(env.GAMEID, 'umu-42')
  // 同时覆盖图形配置中的合并顺序和上游接受的选项名称。
  assert.match(env.DXVK_CONFIG, /dxvk\.maxFrameRate=60.*dxgi\.syncInterval=0/)
  assert.equal(env.VKD3D_CONFIG, 'single_queue,nodxr')
  assert.equal(env.VKD3D_FEATURE_LEVEL, '12_0')
  // 默认的 none 可以调节；宿主显式传入的空串不能被当成缺失。
  assert.equal(env.VKD3D_DEBUG, 'none')
  assert.equal(envProvenance.defaultVkd3dDebug, true)
  const inherited = launchEnvironment({ config }, files, { VKD3D_DEBUG: '' })
  assert.equal(inherited.env.VKD3D_DEBUG, '')
  assert.equal(inherited.envProvenance.defaultVkd3dDebug, false)
})

async function fakeProton(root) {
  const tool = join(root, 'Proton fixture')
  const commands = join(root, 'bin')
  const launcher = join(commands, 'umu-run')
  // 只声明 Wine 能力，图形日志级别不应依赖脚本文本里有没有变量名。
  await fixtureFile(join(tool, 'proton'), 'WINEDEBUG\n', 0o700)
  await fixtureFile(join(tool, 'version'), '1794582524 Proton-11.0\n')
  await fixtureFile(join(tool, 'toolmanifest.vdf'))
  // 假 UMU 记录收到的参数和环境，并将退出码交回真实监督链路。
  await fixtureFile(launcher, '#!/usr/bin/node\nconst fs = require("node:fs");\n' +
    'const args = process.argv.slice(2), e = process.env;\n' +
    'const frame = JSON.stringify({args, env: e.WINEPREFIX, delivered: Object.fromEntries(["PROTONPATH", "PROTON_LOG", "DXVK_ASYNC", "DXVK_LOG_LEVEL", "DXVK_LOG_PATH", "WINEDEBUG", "VKD3D_DEBUG", "STEAMDECK", "SteamOS", "EMPTY_ONE", "NOTE", "DUP_KEY", "API_TOKEN_PRIVATE"].map(k => [k, e[k]]))});\n' +
    // 不带选项名回显合成凭据，覆盖快照之外的原生输出。
    'fs.appendFileSync(e.FIXTURE_LOG, frame + "\\n");\n' +
    'for (let i = 0; i < args.length; i++) {\n' +
    '  if (args[i].startsWith("--token=")) console.error(args[i].slice(8));\n' +
    '  if (args[i] === "--token") console.error(args[++i]);\n' +
    '}\n' +
    'if (e.API_TOKEN_PRIVATE) console.error(e.API_TOKEN_PRIVATE);\n' +
    'if (e.WINE_ERROR && !args[0].endsWith("reg.exe")) { console.error(" ".repeat(5000)); console.error(e.WINE_ERROR); process.exitCode = 53; }\n' +
    'if (!args[0].endsWith("reg.exe")) console.log("info:  DXVK: v3.1.1");\n', 0o700)
  return { tool, commands }
}

async function runWorker(mode, input, path, inherited = {}) {
  // 直接走打包入口的标准流协议，子进程 PATH 不影响同一测试文件中的其他场景。
  const worker = resolve('tests/electron/fixtures/worker.mjs')
  const payload = JSON.stringify(input)
  const temporarySession = mode === 'launch' && await mkdtemp(join(tmpdir(), 'ssmt4-scope-'))
  const session = temporarySession && await mkdir(join(temporarySession, randomUUID().replaceAll('-', '')), { recursive: true })
  return new Promise((resolveRun, reject) => {
    const env = { ...process.env, ...inherited, PATH: session ? path + ':' + process.env.PATH : path }
    // 子进程应按普通 Node 程序写回 JSON，不能继承测试进程的事件流协议。
    delete env.NODE_TEST_CONTEXT
    const child = spawn(process.execPath, session ? [worker, mode, session] : [worker, mode], { env })
    let output = '', error = ''
    child.once('error', reject)
    child.stdout.setEncoding('utf8').on('data', part => { output += part })
    child.stderr.setEncoding('utf8').on('data', part => { error += part })
    child.once('close', code => {
      // 私有帧流的最后一行仍有价值；失败场景也解析它而不丢弃 stdout。
      if (mode === 'launch' && input.diagnostics) {
        try { return resolveRun({ code, error, frames: output.trimEnd().split('\n').filter(Boolean).map(line => JSON.parse(line)) }) }
        catch (cause) { return reject(cause) }
      }
      if (code !== 0 || !output) return reject(new Error(error || mode + ' 缺少运行回执'))
      try { resolveRun(JSON.parse(output)) } catch (cause) { reject(cause) }
    })
    child.stdin.end(payload)
  }).finally(() => temporarySession && rm(temporarySession, { recursive: true, force: true }))
}

test('执行器拒绝旧部署动作，即使请求同时携带可预览的启动档案', async () => {
  const profile = { runtime: { mode: 'native' }, launch: { executable: '/usr/bin/true' } }
  await assert.rejects(runWorker('deploy-migoto', { profile }, ''), /^Error: 游戏执行器请求无效。$/)
})

test('启动服务不可用时不回显档案、环境或子进程错误', async t => {
  const root = await temporary(t)
  const profile = { launch: { args: 'private-argument' } }
  const missing = join(root, 'missing-service')
  // 执行器收到明确的宿主路径时不能退回工作树二进制。
  await assert.rejects(runWorker('paths', { profile }, '', { SSMT4_GAME_HOST: missing }), error => {
    assert.match(error.message, /游戏启动服务不可用/)
    assert.doesNotMatch(error.message, /private-argument|missing-service/)
    return true
  })
})

test('自动路径不依赖 Proton，工作目录跟随实际入口而非链接地址', async t => {
  const root = await temporary(t)
  const target = { gameDir: join(root, 'managed'), entry: 'bin/Game name.exe' }
  const installed = join(target.gameDir, target.entry), custom = join(root, 'custom', 'game.exe')
  const link = join(root, 'override.exe')
  await Promise.all([fixtureFile(installed), fixtureFile(custom)])
  await symlink(custom, link)
  const profile = { runtime: { proton: { version: 'custom', directory: join(root, 'missing-proton') } } }
  // 即使运行环境缺失，查询仍返回与实际启动相同的规范路径和入口父目录。
  assert.deepEqual(await runWorker('paths', { profile, target }, ''), { executable: installed, cwd: dirname(installed) })
  const override = { ...profile, launch: { executable: link } }
  assert.deepEqual(await runWorker('paths', { profile: override, target }, ''), { executable: custom, cwd: dirname(custom) })
})

test('预览不执行程序，启动按顺序运行脚本并将环境交给 UMU', async t => {
  const root = await temporary(t)
  const { tool, commands } = await fakeProton(root)
  const exe = join(root, 'Game name.exe')
  const registryFile = join(root, 'game.reg')
  const log = join(root, 'capture.jsonl')
  const preScript = join(root, 'pre'), postScript = join(root, 'post')
  const script = stage => `#!/bin/sh\nprintf '{"stage":"${stage}","value":"%s"}\\n' "$DUP_KEY" >> "$FIXTURE_LOG"\n`
  await Promise.all([fixtureFile(exe), fixtureFile(registryFile)])
  await Promise.all([fixtureFile(preScript, script('pre'), 0o700), fixtureFile(postScript, script('post'), 0o700)])
  // 两次注册表调用和一次真正启动共享同一 Prefix，但只有后者应执行游戏参数。
  const profile = {
    runtime: { proton: { version: 'custom', directory: tool, windows: '11', registryFile }, vkd3d: { forceDx12: true } },
    launch: { executable: exe, prefix: root, args: '%command% "two words"', preScript, postScript,
      env: [{ key: 'FIXTURE_LOG', value: log }, { key: 'DUP_KEY', value: 'old' }, { key: 'DUP_KEY', value: 'last' }] },
  }
  const preview = await runWorker('preview', { profile }, commands)
  assert.match(preview.command, /"two words" -dx12$/)
  // 即使预览引用真实路径，测试程序的日志也不应出现。
  const previewLog = readFile(log)
  await assert.rejects(previewLog, { code: 'ENOENT' })
  assert.deepEqual(await runWorker('launch', { profile, lockedPrefix: root }, commands), { completed: true })
  const [pre, imported, windows, game, post] = (await readFile(log, 'utf8')).trim().split('\n').map(line => JSON.parse(line))
  // 两个脚本和真正的子进程分别写下收到的值；日志顺序同时验证脚本的等待边界。
  assert.deepEqual(pre, { stage: 'pre', value: 'last' })
  assert.deepEqual(post, { stage: 'post', value: 'last' })
  assert.deepEqual([imported.env, windows.env, game.env], [root, root, root])
  assert.equal(imported.args[1], 'import')
  assert.ok(windows.args.includes('win11'))
  assert.deepEqual(game.args, [exe, 'two words', '-dx12'])
  assert.equal(game.delivered.DUP_KEY, 'last')
})

function launchPages(frames, event) {
  return frames.filter(frame => frame.kind === 'launch' && frame.event.event === event).map(frame => frame.event.message)
}

async function configuredUmu(t) {
  const root = await temporary(t)
  const { tool, commands } = await fakeProton(root)
  const log = join(root, 'argv'), exe = join(root, 'nested', 'custom.exe')
  const wrapper = join(commands, 'Custom Wrapper')
  const target = { gameDir: root, entry: 'original.exe', launcher: 'wrapper.exe', prefix: root, steamDeck: true }
  // 普通值覆盖内联选项、空参数与路径；选项和变量分别交付合成凭据。
  const args = ['two words', '', '--mode=cinematic', '--token=inlinePrivate', '--token', '-nextCredential',
    '-windowed', '/game/data', 'https://example.invalid', '-dx12']
  const env = Object.entries({ FIXTURE_LOG: log, DXVK_ASYNC: '1', DXVK_LOG_LEVEL: 'info', VKD3D_DEBUG: 'none',
    PROTON_LOG: '0', NOTE: 'ordinary environment value', API_TOKEN_PRIVATE: 'private-env-value',
    EMPTY_ONE: '', DUP_KEY: 'old' }).map(([key, value]) => ({ key, value }))
  // 末行赢；快照只能核对最终值，不能声称两条配置都生效。
  env.push({ key: 'DUP_KEY', value: 'current value' })
  const profile = {
    runtime: { proton: { version: 'custom', directory: tool, log: true, gamescopeResolution: '1280x720',
      gameMode: true, mangoHud: true }, dxvk: { version: 'bundled' }, vkd3d: { version: 'bundled', forceDx12: true } },
    launch: { executable: exe, args: `"${wrapper}" --wrapper-flag "wrapper value" %command% ${args.slice(0, -1).map(x => JSON.stringify(x)).join(' ')}`, env },
  }
  // 包装程序也检查自己收到的参数，不让快照反过来成为夹具的真值。
  await Promise.all([
    fixtureFile(wrapper, '#!/bin/sh\n[ "$1" = --wrapper-flag ] && [ "$2" = "wrapper value" ] || exit 64\nshift 2\nexec "$@"\n', 0o700),
    fixtureFile(join(commands, 'gamescope'), '#!/bin/sh\n[ "$1 $2 $3 $4 $5" = "-w 1280 -h 720 --" ] || exit 65\nshift 5\nexec "$@"\n', 0o700),
    ...['gamemoderun', 'mangohud'].map(name => fixtureFile(join(commands, name), '#!/bin/sh\nexec "$@"\n', 0o700)),
  ])
  await fixtureFile(exe)
  return { root, commands, tool, log, exe, wrapper, target, profile, args }
}

// 同为 53，只在 Wine 明确报告 UMU 导入失败时归因。错误落在 stderr 的前 4 KiB 之外。
for (const name of ['umu.exe', 'game.exe']) test(`按 Wine 日志区分加载失败的程序 ${name}`, async t => {
  const { root, commands, profile } = await configuredUmu(t)
  const WINE_ERROR = `0024:err:module:loader_init Importing dlls for L"C:\\windows\\system32\\${name}" failed, status c0000135`
  const { frames, error } = await runWorker('launch', { profile, lockedPrefix: root, diagnostics: {} }, commands, { WINE_ERROR })
  assert.equal(frames.find(frame => frame.kind === 'exit')?.code, 53, error)
  assert.match(error, name === 'umu.exe' ? /兼容层加载依赖 DLL 失败（53）/ : /游戏启动命令非正常退出（53）/)
  assert.doesNotMatch(error, /system32/)
})

test('实际 UMU 收到 Windows 前置、包装器和原始用户环境；快照显示生效值', async t => {
  const fixture = await configuredUmu(t)
  const { root, commands, log, exe, target, profile, args, tool } = fixture
  // 缺少必需前置时，预览和启动共用的解析器返回可操作的错误。
  await assert.rejects(runWorker('preview', { profile, target }, commands), /缺少启动前置/)
  // 模拟 UMU 接受包装器和 Windows 路径；没有网络依赖或真实游戏进程。
  await fixtureFile(join(root, target.launcher))
  const preview = await runWorker('preview', { profile, target }, commands)
  assert.match(preview.command, /wrapper\.exe/)
  // 让继承和诊断预设都与显式值冲突，覆盖交付优先级。
  const diagnostics = { 'runtime.wine': 'INFO', 'graphics.dxvk': 'DEBUG', 'graphics.vkd3d': 'INFO' }
  const inherited = { DXVK_LOG_LEVEL: 'warn', DXVK_LOG_PATH: undefined, VKD3D_DEBUG: 'trace',
    WINEDEBUG: undefined, PROTON_LOG_DIR: undefined, GAME_RUNTIME_FIXTURE_HOST_ONLY: 'do not enumerate' }
  const { frames, code, error } = await runWorker('launch', { profile, target, lockedPrefix: root, diagnostics }, commands, inherited)
  assert.equal(code, 0, error)
  // 真值由被启动进程写入独立夹具，不从诊断帧推导。
  const call = JSON.parse((await readFile(log, 'utf8')).trim().split('\n').at(-1))
  assert.deepEqual(call.args, [join(root, target.launcher), 'Z:' + exe.replaceAll('/', '\\'), ...args])
  assert.equal(call.env, root)
  assert.deepEqual(call.delivered, { PROTONPATH: tool, PROTON_LOG: '0', DXVK_ASYNC: '1',
    DXVK_LOG_LEVEL: 'info', DXVK_LOG_PATH: 'none', WINEDEBUG: '-all,err+all,warn+all',
    VKD3D_DEBUG: 'none', EMPTY_ONE: '', NOTE: 'ordinary environment value', DUP_KEY: 'current value',
    STEAMDECK: '1', SteamOS: '1', API_TOKEN_PRIVATE: 'private-env-value' })
  assertUmuHeader(frames)
  assertUmuArguments(frames, fixture, call.args)
  assertUmuEnvironment(frames, call.delivered, fixture)
  // 分类和版本证据与原始 stderr 正文一起保留。
  assert.ok(frames.some(frame => frame.event?.fields?.reportedVersion === '3.1.1'))
  const stderr = frames.filter(frame => frame.kind === 'record' && frame.event.module === 'application.stderr')
  assert.deepEqual(stderr.map(frame => frame.event.message), ['inlinePrivate', '-nextCredential', 'private-env-value'])
  const transcript = JSON.stringify(frames)
  assert.doesNotMatch(transcript, /GAME_RUNTIME_FIXTURE_HOST_ONLY|do not enumerate/)
})

function assertUmuHeader(frames) {
  // 原选目录和运行时构建是不同字段；两者都不等于组件自报版本。
  const { fields } = frames[0]
  assert.equal(frames[0].kind, 'start')
  assert.equal(fields.commandRole, 'launcherOrWrapper')
  assert.equal(fields.executableName, 'custom.exe')
  assert.equal(fields.protonDirectoryName, 'Proton fixture')
  assert.equal(fields.protonBuild, '1794582524 Proton-11.0')
  assert.equal(fields.stagedProton, false)
  assert.equal(fields.dxvkMode, 'bundled')
  assert.equal(fields.vkd3dMode, 'bundled')
  assert.deepEqual(frames.at(-1).pipeEof, { stdout: true, stderr: true })
  assert.equal(frames.at(-1).kind, 'counts')
}

function assertUmuArguments(frames, { commands, wrapper }, delivered) {
  const messages = launchPages(frames, 'launch_arguments')
  // 核对真实包装器顺序与 UMU 收到的 Windows 路径，而不是原选文件名。
  assert.equal(messages[0],
    `argv[0..7] (total=24): ${JSON.stringify(wrapper)} "--wrapper-flag" "wrapper value" ${JSON.stringify(join(commands, 'gamescope'))} "-w" "1280" "-h" "720"`)
  const middle = ['--', ...['gamemoderun', 'mangohud', 'umu-run'].map(name => join(commands, name)), ...delivered.slice(0, 4)]
  assert.equal(messages[1], `argv[8..15] (total=24): ${middle.map(value => JSON.stringify(value)).join(' ')}`)
  assert.equal(messages[2], `argv[16..23] (total=24): ${delivered.slice(4).map(value => JSON.stringify(value)).join(' ')}`)
}

function assertUmuEnvironment(frames, delivered, { root, log }) {
  const text = launchPages(frames, 'launch_environment').join('\n')
  // 用独立的子进程记录核对实际值；本次请求生成的日志变量也须可见。
  assert.ok(!text.includes('DUP_KEY="old"'))
  for (const [key, value] of Object.entries({ ...delivered, WINEPREFIX: root, FIXTURE_LOG: log })) {
    const assignment = `${key}=${JSON.stringify(value)}`
    assert.ok(text.includes(assignment), assignment)
  }
}

test('阶段失败只发送一次；游戏退出、原生错误类别与后置失败彼此独立', async t => {
  const root = await temporary(t)
  const game = join(root, 'game'), postScript = join(root, 'post'), broken = join(root, 'broken')
  await Promise.all([
    fixtureFile(game, '#!/bin/sh\nprintf "permission denied: private error\\n" >&2\nexit 3\n', 0o700),
    fixtureFile(postScript, '#!/bin/sh\nprintf "failed to create Vulkan instance\\n" >&2\nexit 8\n', 0o700),
    fixtureFile(broken, '#!/missing-interpreter\n', 0o700),
  ])
  // 区分真正的 PID 前失败、游戏退出以及游戏已退出后的脚本故障。
  const run = launch => runWorker('launch', { diagnostics: {}, profile: { runtime: { mode: 'native' }, launch } }, root)
  const failed = result => result.frames.filter(frame => frame.kind === 'failed')
  const preparation = await run({ executable: join(root, 'missing') })
  assert.equal(preparation.code, 1)
  assert.deepEqual(preparation.frames, [{ kind: 'failed', stage: 'preparation' }])
  const spawn = await run({ executable: broken })
  assert.deepEqual(failed(spawn), [{ kind: 'failed', stage: 'spawn', category: 'ENOENT' }])
  assert.ok(!spawn.frames.some(frame => ['start', 'launch', 'exit'].includes(frame.kind)))
  // stderr 类别补充退出状态，但不会伪造启动失败。
  const exit = await run({ executable: game })
  assert.equal(exit.code, 1)
  assert.deepEqual(failed(exit), [])
  assert.deepEqual(exit.frames.find(frame => frame.kind === 'exit'), { kind: 'exit', code: 3, signal: null, reason: 'permissionDenied' })
  assert.ok(exit.frames.some(frame => frame.event?.module === 'application.stderr' && frame.event.message === 'permission denied: private error'))
  const post = await run({ executable: game, postScript })
  // 后置脚本自己的失败不能覆盖已有的退出记录。
  assert.deepEqual(post.frames.find(frame => frame.kind === 'exit'), exit.frames.find(frame => frame.kind === 'exit'))
  assert.deepEqual(failed(post), [{ kind: 'failed', stage: 'post_script', category: 'vulkanInitialization' }])
  assert.equal(post.frames.at(-1).kind, 'counts')
})
