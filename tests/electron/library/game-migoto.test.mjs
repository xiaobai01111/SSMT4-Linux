import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { copyFile, link, mkdir, readFile, rm, symlink } from 'node:fs/promises'
import { dirname, join, relative } from 'node:path'
import test from 'node:test'
import { planGame, runPayload } from '../fixtures/runtime.mjs'
import { migotoPaths } from '../fixtures/migoto-layout.mjs'
import { runtimeQuery } from '../fixtures/native.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace, readinessReport, readFixtureJson, windowsPath } from './game-runtime-files.mjs'

// 所有资源写入均落在独占目录，测试不会读取活动的 3DMigoto 配置。
const workspace = t => fixtureWorkspace(t, 'ssmt4-migoto-')
// 不执行测试中的 PE 占位文件；只核对交付给 Proton 的启动计划。
const artifact = (path, content = 'fixture') => fixtureFile(path, content, 0o700)

test('两级开关决定是否将已登记游戏入口换成同一 Proton 中的 Bridge', async t => {
  // 游戏编号超过 JS 安全整数范围时也不能写入别的任务。
  const root = await workspace(t), taskId = '9007199254740993'
  const tool = join(root, 'Proton'), prefix = join(root, 'Prefix')
  const target = { gameDir: join(root, 'Game', taskId, 'Game'), entry: 'bin/Game name.exe', prefix }
  const runtime = { proton: { version: 'custom', directory: tool, pressureVessel: false },
    vkd3d: { forceDx12: true, config: 'dxr' } }
  const migoto = { dataDir: root, taskId, importer: 'wwmi', dx11: { argument: '-dx11' },
    options: { arguments: '"" -force-vulkan -DX11 -dx12=1', priority: 'normal' } }
  const app = join(target.gameDir, target.entry)
  await Promise.all([artifact(app), artifact(join(tool, 'proton')), artifact(join(tool, 'toolmanifest.vdf')), artifact(join(prefix, 'fixture'))])
  const config = enabled => readLaunchRequest({ runtime, launch: { migotoEnabled: enabled,
    args: '"value with spaces" -force-d3d12 -krqlv=hd' } })
  const preview = (enabled, state) => planGame(root, { config: config(enabled), target, migoto: state })
  // 全局关闭不传桥接快照；游戏关闭也不能使用假设的残留快照。
  for (const ordinary of [await preview(true), await preview(false, migoto)]) {
    assert.deepEqual(ordinary.windowsArgv, [app, 'value with spaces', '-force-d3d12', '-krqlv=hd', '-dx12'])
    assert.equal(ordinary.env.VKD3D_CONFIG, 'dxr')
  }
  const modded = await preview(true, migoto)
  assert.equal(modded.windowsArgv[0], join(root, '3DMigoto', taskId, 'ssmt4-bridge.exe'))
  assert.equal(modded.windowsArgv[1], '--config')
  assert.ok(!modded.windowsArgv.includes(app))
  assert.deepEqual(modded.bridge.config.game.start_args, ['"value with spaces"', '-krqlv=hd', '""', '-dx11'])
  assert.deepEqual(Object.keys(modded.bridge.config).sort(), ['backend', 'environment', 'game', 'identity', 'loader', 'migoto', 'paths', 'schemaVersion'])
  assert.deepEqual(modded.bridge.config.migoto, { use_hook: false })
  assert.equal(modded.bridge.paths.mods, join(root, 'Game', taskId, 'Mod/DX11/Mods'))
  // 游戏只收到 DX11 开关；Proton 及图形组件的配置仍与普通启动一致。
  assert.equal(modded.files.proton, tool)
  assert.equal(modded.env.VKD3D_CONFIG, 'dxr')
  // 同名导入器的清单也能换参，不能按 ID 恢复旧开关。
  for (const [importer, flag] of [['zzmi', '-use-d3d11'], ['efmi', '-force-d3d11'], ['srmi', '-force-d3d11'],
    ['gimi', '-force-d3d11'], ['himi', '-force-d3d11'], ['wwmi', '-changed-renderer']]) {
    const { bridge } = await preview(true, { ...migoto, importer, dx11: { argument: flag } })
    assert.deepEqual(bridge.config.game.start_args, ['"value with spaces"', '-krqlv=hd', '""', flag])
  }
  // 预览不部署包、创建目录或启动任何进程。
  await assertMissing(modded.bridge.path, readFile)
})

test('DX11 直启只采用快照开关，合并参数时保留普通参数和 Windows 转义', async t => {
  const root = await workspace(t)
  const target = { gameDir: root, entry: 'sample.exe', prefix: root }
  for (const name of [target.entry, 'proton', 'toolmanifest.vdf']) await artifact(join(root, name))
  const config = readLaunchRequest({ launch: { migotoEnabled: true, args: '-sample-d3d11 -dx12 "two words" -sample-d3d11-extra' },
    runtime: { proton: { version: 'custom', directory: root, pressureVessel: false } } })
  const options = { arguments: `"" -SAMPLE-D3D11=1 -force-vulkan -sm6 'with "quotes"'` }
  const snapshot = { dataDir: root, taskId: '42', importer: 'sample-mi', options }
  const preview = (dx11, policy = {}) => planGame(root, { config, target, migoto: { ...snapshot, dx11, ...policy } })
  const declared = { argument: '-sample-d3d11' }
  const { bridge } = await preview(declared)
  assert.equal(bridge.optimizeDx11Ini, false)
  // 两处重复项和冲突开关被清理，名字相似的普通参数不能被误删。
  assert.deepEqual(bridge.config.game.start_args, ['"two words"', '-sample-d3d11-extra', '""', '"with \\"quotes\\""', '-sample-d3d11'])
  for (const dx11 of [undefined, {}, { argument: '' }, { argument: '-a -b' }, { argument: ['-a'] }, { argument: '-a\n' }]) {
    await assert.rejects(preview(dx11), /DX11.*更新 3DMigoto 资源.*sources\.dx11/)
  }
  // 只在 Linux 计划保留策略，不能带入 Windows 配置或覆盖直启参数。
  for (const optimizeDx11Ini of [true, false]) {
    const plan = await preview(declared, { optimizeDx11Ini })
    assert.equal(plan.bridge.optimizeDx11Ini, optimizeDx11Ini)
    assert.deepEqual(plan.bridge.config, bridge.config)
  }
  for (const optimizeDx11Ini of ['true', 'false', 1, 0, [], {}, null]) {
    await assert.rejects(preview(declared, { optimizeDx11Ini }), /optimizeDx11Ini.*布尔值/)
  }
  // 关闭 Mod 不要求旧快照具备直启能力，也不处理导入器的附加参数。
  config.launch.migotoEnabled = false
  assert.deepEqual((await preview()).windowsArgv, [join(root, target.entry), '-sample-d3d11', '-dx12', 'two words', '-sample-d3d11-extra'])
})

test('外部游戏仅用已登记入口加载 Mod，工作区不会跟随正文映射', async t => {
  const root = await workspace(t), taskId = '42'
  const tool = join(root, 'Proton'), task = join(root, 'Game', taskId), external = join(root, '资料盘 A')
  const target = { gameDir: join(task, 'Body'), entry: 'Client/Win64/游戏.exe', prefix: join(task, 'Prefix'), imported: true }
  const executable = join(external, target.entry), other = join(root, 'other', target.entry)
  for (const path of [executable, other, join(tool, 'proton'), join(tool, 'toolmanifest.vdf'), join(target.prefix, 'fixture')]) {
    await artifact(path)
  }
  await fixtureIo(symlink, external, target.gameDir)
  const migoto = { dataDir: root, taskId, importer: 'wwmi', dx11: { argument: '-dx11' }, options: { arguments: '', priority: 'normal' } }
  const config = launch => readLaunchRequest({ launch: { migotoEnabled: true, ...launch },
    runtime: { proton: { version: 'custom', directory: tool, pressureVessel: false } } })
  const preview = launch => planGame(root, { config: config(launch), target, migoto })

  // 默认 Proton 使用编号下的私有 Prefix，Bridge 通过真实入口目录读取原游戏。
  const { files, bridge } = await preview()
  assert.equal(files.executable, executable)
  assert.equal(files.cwd, dirname(executable))
  assert.equal(files.prefix, target.prefix)
  assert.equal(bridge.config.paths.game_folder.replaceAll('\\', '/'), `Z:${dirname(executable)}`)
  assert.equal(bridge.paths.mods, join(task, 'Mod/DX11/Mods'))
  assert.equal(bridge.paths.shaders, join(task, 'Mod/DX11/ShaderFixes'))
  assert.deepEqual(Object.keys(bridge.config.paths).sort(), ['game_exe', 'game_folder', 'importer_folder'])
  // 即使另一份 EXE 同名、可读，也不能获得此游戏的导入器。
  await assert.rejects(preview({ executable: other }), /仅支持此游戏登记的 Windows 入口/)
  await assert.rejects(preview({ cwd: dirname(other) }), /工作目录必须位于已登记的外部游戏根内/)
  assert.equal((await planGame(root, { config: config({ executable: other }), target })).files.executable, other)
})

test('导入后的 DX11 和 DX12 预检只对不同的真实主程序报告两条路径', async t => {
  const root = await workspace(t)
  const target = { gameDir: root, importRoot: root, entry: 'Bin/Game.exe', imported: true }
  const app = await artifact(join(root, target.entry))
  const snapshot = { dataDir: root, taskId: '42', importer: 'sample', dx11: { argument: '-dx11' }, options: { arguments: '' },
    dx12: { importer: 'projectbunny', argument: '-dx12', version: 'v1.0.0', sha256: '0'.repeat(64) } }
  // 同一个根中可以同时存在两个可读的 EXE，不能用目录相同代替入口一致。
  const custom = await artifact(join(target.gameDir, 'Launcher.exe'))
  const alias = join(root, 'Alias.exe')
  await fixtureIo(symlink, app, alias)
  for (const migotoMode of ['dx11', 'dx12']) {
    const check = executable => readinessReport(snapshot, { migotoMode, executable }, target).checks.find(row => row.id === 'target')
    const result = check(custom)
    assert.equal(result.status, 'missing')
    assert.deepEqual(result.entryConflict, { registered: app, custom })
    // 自动选择和路径别名均解析到原入口，不能继续报告上次的冲突。
    assert.deepEqual(check(''), { id: 'target', status: 'verified' })
    assert.deepEqual(check(alias), { id: 'target', status: 'verified' })
  }
})

test('官方启动链交给 Bridge 两个不同的入口，并绑定到已登记的正文', async t => {
  const root = await workspace(t), taskId = '42', prefix = join(root, 'Wine Prefix')
  const entry = 'C:/Program Files/Publisher/Launcher.exe', launcher = join(prefix, 'drive_c', entry.slice(3))
  const gameDir = join(root, '资料盘 A')
  const body = join(gameDir, 'Bin', '游戏.exe'), other = join(root, 'other', '游戏.exe')
  for (const path of [launcher, body, other, join(root, 'proton'), join(root, 'toolmanifest.vdf')]) await artifact(path)
  const config = readLaunchRequest({ launch: { migotoEnabled: true },
    runtime: { proton: { version: 'custom', directory: root, pressureVessel: false } } })
  const migoto = { dataDir: root, importer: 'efmi', taskId, options: { injection: 'hook', arguments: '', timeout: 120 } }
  // 两种收据表达方式共享同一套 Windows 契约：只有 C: 关联需要显式正文快照。
  const c = { gameDir, entry, prefix }, g = { gameDir, entry: 'Bin/游戏.exe', prefix,
    prefixLauncher: { name: 'Publisher', path: entry.slice(3) } }
  // 发行方启动器即使不接收直启参数，仍要传递资源明确选择的 INI 策略。
  const dx11 = { argument: '-force-d3d11' }
  const policies = [{}, { dx11 }, { dx11, optimizeDx11Ini: false }, { optimizeDx11Ini: false }, { optimizeDx11Ini: true }]
  const routes = policies.flatMap(policy => [[c, body, policy], [g, undefined, policy]])
  for (const [target, publisherBody, policy] of routes) {
    const plan = await planGame(root, { config, target, migoto: { ...migoto, publisherBody, ...policy } })
    assert.equal(plan.bridge.optimizeDx11Ini, policy.optimizeDx11Ini === true)
    assert.deepEqual(plan.windowsArgv, [plan.bridge.paths.bridge, '--config', windowsPath(plan.bridge.path)])
    assert.equal(plan.files.prefix, prefix)
    const { game, paths, migoto: runtime } = plan.bridge.config
    // 附加参数只属于本体；官方启动器参数和工作目录不能被导入器设置替换。
    assert.equal(game.start_exe, windowsPath(launcher))
    assert.equal(game.process_name, windowsPath(body))
    assert.equal(game.process_start_method, 'Publisher')
    assert.deepEqual(game.start_args, [])
    assert.equal(game.work_dir, windowsPath(dirname(body)))
    assert.equal(game.process_timeout, 120)
    assert.equal(paths.game_exe, '游戏.exe')
    assert.equal(runtime.use_hook, false)
    // 暂时禁用全局开关不能改写发行方 EXE 或锁定的 Prefix。
    assert.deepEqual((await planGame(root, { config, target })).windowsArgv, [launcher])
  }
  const linked = join(gameDir, 'linked.exe')
  await fixtureIo(symlink, other, linked)
  const alias = join(gameDir, 'launcher-alias.exe')
  // 路径别名不得让启动器以本体身份进入 Windows 等待逻辑。
  await fixtureIo(link, launcher, alias)
  for (const publisherBody of [undefined, launcher, alias, linked, join(root, 'missing.exe')]) {
    // 丢失或被替换时不得把启动器当成可用的后备目标。
    await assert.rejects(planGame(root, { config, target: c, migoto: { ...migoto, publisherBody } }), /需要已登记且可读取的游戏本体 EXE/)
  }
  // 分离启动器的本体仍必须属于已登记根；不可通过同名目录越界。
  await assert.rejects(planGame(root, { config, target: { ...g, entry: '../other/游戏.exe' }, migoto }), /可读取的游戏本体/)
  const options = { ...migoto.options, arguments: '-force-d3d11' }
  await assert.rejects(planGame(root, { config, target: c, migoto: { ...migoto, publisherBody: body, options } }), /在发行方启动器内配置/)
})

test('Mod 进程看到签名编译器但读不到禁用 Mod，普通进程仍看到宿主文件', async t => {
  const available = spawnSync('bwrap', ['--bind', '/', '/', '--', '/usr/bin/true'])
  if (available.status !== 0) return t.skip('需要 bubblewrap 和用户挂载命名空间')
  const root = await workspace(t), prefix = join(root, 'Wine Prefix'), libraries = join(root, 'XXMI')
  const name = 'd3dcompiler_47.dll', target = join(prefix, 'drive_c', 'windows', 'system32', name)
  await artifact(target, 'Wine builtin')
  const mods = join(root, 'Mod/DX11/Mods'), stored = join(mods, '.Mods/Outfit.disable/disabled.ini')
  await artifact(stored, 'disabled mod')
  const ini = await artifact(join(root, 'session.ini'), 'session overrides')
  const template = await artifact(join(root, 'template.ini'), 'issued template')
  await fixtureIo(symlink, '.', join(prefix, 'pfx'))
  await artifact(join(libraries, name), 'XXMI compiler')
  const run = ({ command: [exe, ...args], env }) => spawnSync(exe, args, { env, encoding: 'utf8' })
  // 由命名空间内的进程读取真实映射，而不是只断言包装命令的参数。
  const command = [process.execPath, '-e', `const fs = require('node:fs'); console.log(fs.readFileSync(process.argv[1], 'utf8'));
    console.log(process.env.WINEDLLOVERRIDES); console.log(fs.existsSync(process.argv[2]));
    console.log(fs.readFileSync(process.argv[3], 'utf8'))`, target, stored, template]
  const plan = { files: { prefix }, command, env: { ...process.env, WINEDLLOVERRIDES: 'd3dcompiler_47=b;dxgi=n,b' } }
  const binding = runtimeQuery('dx11-bind', { ...plan, bridge: { ini, paths: { libraries, mods, ini: template } } })
  const modded = run({ ...binding, env: { ...plan.env, ...binding.env } })
  assert.equal(modded.status, 0, modded.stderr)
  assert.equal(modded.stdout, 'XXMI compiler\nd3dcompiler_47=b;dxgi=n,b;d3dcompiler_47=n\nfalse\nsession overrides\n')
  // 同一前缀的普通启动不会继承挂载或 DLL 选择。
  const ordinary = run(plan)
  assert.equal(ordinary.status, 0, ordinary.stderr)
  assert.equal(ordinary.stdout, 'Wine builtin\nd3dcompiler_47=b;dxgi=n,b\ntrue\nissued template\n')
})

test('已有游戏配置或未签名的运行库不能被当成可部署资源', async t => {
  const root = await workspace(t), paths = migotoPaths(root, '42')
  // 与游戏入口不同的工作目录也不能隐藏正文旁的冲突；Linux 和 Windows 都不得改名备份。
  const files = { executable: join(paths.game, 'game.exe'), cwd: root }
  const ini = join(paths.game, 'D3DX.INI')
  await artifact(ini, '用户配置')
  assert.throws(() => runtimeQuery('dx11-session', { bridge: { paths }, files }), /已存在 d3dx.ini/)
  const userIni = await fixtureIo(readFile, ini, 'utf8')
  assert.equal(userIni, '用户配置')
  await fixtureIo(rm, ini)
  const options = { executable: join(root, 'Bridge.exe'), packageDirectory: join(root, 'package'), libraryDirectory: join(root, 'XXMI') }
  // 保留正常的包布局，只破坏签名这一项，验证失败位置确实是验签。
  for (const name of ['d3d11.dll', 'd3dcompiler_47.dll', '3dmloader.dll']) await artifact(join(root, 'XXMI', name), 'not signed')
  // ZIP 中存在正确的文件名还不够；未过验签不得发布任务目录。
  await artifact(join(root, 'XXMI', 'Manifest.json'), '{"signatures":{}}')
  await artifact(join(root, 'package', 'Core', 'config.ini'), '[Constants]')
  await artifact(join(root, 'package', 'd3dx.ini'), '[Loader]')
  await artifact(options.executable, '不应复制的 Bridge')
  assert.throws(() => runtimeQuery('dx11-session', { bridge: { paths, options, importer: 'wwmi' }, files }), /先.*部署/)
  await assertMissing(paths.bridge, readFile)
})

test('独立执行器没有宿主会话时不能写入 DX11 文件', async t => {
  const runtimeDir = await workspace(t)
  await assert.rejects(runPayload({ bridge: { runtimeDir } }, {}, {}), /无法取得 DX11 会话配置/)
  await assertMissing(join(runtimeDir, 'bridge-config.toml'), readFile)
})

test('已验签的 DX11 启动快照只生成配置和 INI 计划，预检不改动部署或玩家文件',
  { skip: !process.env.SSMT4_TEST_XXMI_DIR && '需要正式 XXMI 签名夹具' }, async t => {
    const root = await workspace(t), paths = migotoPaths(root, '42'), prefix = join(paths.game, 'Prefix')
    const tool = join(root, 'Proton'), gameDir = join(paths.game, 'body')
    const target = { gameDir, entry: 'Registered Game.exe', prefix }
    const options = { executable: join(root, 'Bridge.exe'), packageDirectory: join(root, 'package'),
      libraryDirectory: process.env.SSMT4_TEST_XXMI_DIR, method: 'direct', priority: 'normal', arguments: '', delay: 375, timeout: 60 }
    // 预检不允许调用兼容层或启动游戏。
    await artifact(join(tool, 'proton'), '#!/bin/sh\nexit 1\n')
    await artifact(join(tool, 'toolmanifest.vdf'))
    await artifact(join(gameDir, target.entry), 'game remains unchanged')
    await artifact(join(prefix, 'drive_c/windows/system32/d3dcompiler_47.dll'), 'prefix remains unchanged')
    await artifact(join(options.packageDirectory, 'Core/base.ini'), '[Constants]\n')
    const template = '[Loader]\nloader = upstream.exe\n'
    await artifact(join(options.packageDirectory, 'd3dx.ini'), template)
    await artifact(options.executable, 'SSMT4_BRIDGE_CONFIG_TOML_V4')
    await fixtureIo(mkdir, paths.disabledMods, { recursive: true })
    // Rust 测试覆盖正式发布。这里按无回执的旧部署布置正式签名夹具，检查工作器交接。
    await fixtureIo(mkdir, paths.importer, { recursive: true })
    await fixtureIo(mkdir, paths.libraries)
    await fixtureIo(copyFile, options.executable, paths.bridge)
    await fixtureIo(copyFile, join(options.packageDirectory, 'd3dx.ini'), paths.ini)
    for (const name of ['Manifest.json', '3dmloader.dll', 'd3d11.dll', 'd3dcompiler_47.dll']) {
      await fixtureIo(copyFile, join(options.libraryDirectory, name), join(paths.libraries, name))
      if (name.endsWith('.dll')) await fixtureIo(copyFile, join(options.libraryDirectory, name), join(paths.importer, name))
    }
    for (const [name, directory] of [['Mods', paths.mods], ['ShaderFixes', paths.shaders]]) {
      await fixtureIo(symlink, relative(paths.importer, directory), join(paths.importer, name))
    }
    const config = readLaunchRequest({ runtime: { proton: { version: 'custom', directory: tool, pressureVessel: false } },
      launch: { migotoEnabled: true } })
    // 优化授权来自资源快照，不能再由导入器名称覆盖。
    const trigger = 'CheckTextureOverride = ps-t0\n'
    const mod = await artifact(join(paths.mods, 'Example', 'test.ini'), trigger)
    const migoto = { dataDir: root, taskId: '42', importer: 'efmi', dx11: { argument: '-force-d3d11' }, optimizeDx11Ini: true, options }
    const plan = await planGame(root, { config, target, migoto })
    const { config: checked, executable } = runtimeQuery('dx11-session', { bridge: plan.bridge, files: plan.files })
    const { signatures, ...sent } = checked
    assert.deepEqual(sent, plan.bridge.config)
    const release = await readFixtureJson(join(options.libraryDirectory, 'Manifest.json'))
    for (const name of ['3dmloader.dll', 'd3d11.dll', 'd3dcompiler_47.dll']) assert.equal(signatures[name], release.signatures[name])
    const result = runtimeQuery('dx11-ini', { ...migoto, executable, resolution: { width: 2400, height: 1350 } })
    const ini = Buffer.from(result.content, 'base64').toString()
    assert.deepEqual(result.edits.map(edit => edit.offsets), [[0]])
    assert.equal(await fixtureIo(readFile, mod, 'utf8'), trigger)
    await assertMissing(plan.bridge.path, readFile)
    await assertMissing(plan.bridge.ini, readFile)
    for (const setting of ['target = Registered Game.exe', 'loader = ssmt4-bridge.exe', 'dll_initialization_delay = 375', 'screen_width = 2400', 'screen_height = 1350']) {
      assert.ok(ini.includes(setting), setting)
    }
    assert.equal(await fixtureIo(readFile, paths.ini, 'utf8'), template)
    await assertMissing(join(paths.task, 'bridge-config.toml'), readFile)
    assert.equal(await fixtureIo(readFile, join(gameDir, target.entry), 'utf8'), 'game remains unchanged')
    assert.equal(await fixtureIo(readFile, join(prefix, 'drive_c/windows/system32/d3dcompiler_47.dll'), 'utf8'), 'prefix remains unchanged')
  })
