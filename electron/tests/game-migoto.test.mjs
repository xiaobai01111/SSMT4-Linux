import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { planGame } from '../library/game-runtime/execute.mjs'
import { launchWithMigotoCompiler, prepareMigoto } from '../library/game-runtime/migoto.mjs'
import { deploymentFiles, migotoPaths } from '../library/game-runtime/migoto-layout.mjs'
import { readLaunchRequest } from '../library/game-runtime/request.mjs'

async function workspace(t) {
  const path = await mkdtemp(join(tmpdir(), 'ssmt4-migoto-'))
  // 所有资源写入均落在独占目录，测试不会读取活动的 3DMigoto 配置。
  t.after(() => rm(path, { recursive: true, force: true }))
  return path
}

async function artifact(path, content = 'fixture') {
  // 不执行测试中的 PE 占位文件；只核对交付给 Proton 的启动计划。
  try {
    await mkdir(dirname(path), { recursive: true })
    await writeFile(path, content, { mode: 0o700 })
  } catch (cause) {
    throw new Error(`无法在临时工作区准备 ${path}`, { cause })
  }
}

test('两级开关决定是否将已登记游戏入口换成同一 Proton 中的 Bridge', async t => {
  // 游戏编号超过 JS 安全整数范围时也不能写入别的任务。
  const root = await workspace(t), taskId = '9007199254740993'
  const tool = join(root, 'Proton'), prefix = join(root, 'Prefix')
  const target = { gameDir: join(root, 'Game', taskId, 'Game'), entry: 'bin/Game name.exe', prefix }
  const runtime = { proton: { version: 'custom', directory: tool, pressureVessel: false },
    vkd3d: { forceDx12: true, config: 'dxr' } }
  const migoto = { dataDir: root, taskId, importer: 'wwmi', options: { arguments: '"" -force-vulkan -DX11 -dx12=1', priority: 'normal' } }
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
  assert.equal(modded.bridge.config.paths.mod_folder.replaceAll('\\', '/'), `Z:${root}/Game/${taskId}/Mod`)
  // 游戏只收到 DX11 开关；Proton 及图形组件的配置仍与普通启动一致。
  assert.equal(modded.files.proton, tool)
  assert.equal(modded.env.VKD3D_CONFIG, 'dxr')
  for (const [importer, flag] of [['zzmi', '-use-d3d11'], ['efmi', '-force-d3d11'], ['srmi', '-force-d3d11']]) {
    const { bridge } = await preview(true, { ...migoto, importer })
    assert.deepEqual(bridge.config.game.start_args, ['"value with spaces"', '-krqlv=hd', '""', flag])
  }
  // 预览不部署包、创建目录或启动任何进程。
  const configFile = readFile(modded.bridge.path)
  await assert.rejects(configFile, { code: 'ENOENT' })
})

test('Mod 进程看到签名编译器但读不到禁用 Mod，普通进程仍看到宿主文件', async t => {
  const available = spawnSync('bwrap', ['--bind', '/', '/', '--', '/usr/bin/true'])
  if (available.status !== 0) return t.skip('需要 bubblewrap 和用户挂载命名空间')
  const root = await workspace(t), prefix = join(root, 'Wine Prefix'), libraries = join(root, 'XXMI')
  const name = 'd3dcompiler_47.dll', target = join(prefix, 'drive_c', 'windows', 'system32', name)
  await artifact(target, 'Wine builtin')
  const disabledMods = join(root, '.Mod'), stored = join(disabledMods, 'disabled.ini')
  await artifact(stored, 'disabled mod')
  await symlink('.', join(prefix, 'pfx'))
  await artifact(join(libraries, name), 'XXMI compiler')
  const run = ({ command: [exe, ...args], env }) => spawnSync(exe, args, { env, encoding: 'utf8' })
  // 由命名空间内的进程读取真实映射，而不是只断言包装命令的参数。
  const command = [process.execPath, '-e', `const fs = require('node:fs'); console.log(fs.readFileSync(process.argv[1], 'utf8'));
    console.log(process.env.WINEDLLOVERRIDES); console.log(fs.existsSync(process.argv[2]))`, target, stored]
  const plan = { files: { prefix }, command, env: { ...process.env, WINEDLLOVERRIDES: 'd3dcompiler_47=b;dxgi=n,b' } }
  const modded = run(await launchWithMigotoCompiler({ ...plan, bridge: { paths: { libraries, disabledMods } } }))
  assert.equal(modded.status, 0, modded.stderr)
  assert.equal(modded.stdout, 'XXMI compiler\nd3dcompiler_47=b;dxgi=n,b;d3dcompiler_47=n\nfalse\n')
  // 同一前缀的普通启动不会继承挂载或 DLL 选择。
  const ordinary = run(await launchWithMigotoCompiler(plan))
  assert.equal(ordinary.status, 0, ordinary.stderr)
  assert.equal(ordinary.stdout, 'Wine builtin\nd3dcompiler_47=b;dxgi=n,b\ntrue\n')
})

test('已有游戏配置或未签名的运行库不能被当成可部署资源', async t => {
  const root = await workspace(t), paths = migotoPaths(root, '42')
  // Bridge 会尝试备份已存在的 INI；执行器必须先拦截，不覆盖用户资产。
  const ini = join(paths.game, 'D3DX.INI')
  await artifact(ini, '用户配置')
  await assert.rejects(prepareMigoto({ paths }, paths.game), /已存在 d3dx.ini/)
  const userIni = await readFile(ini, 'utf8')
  assert.equal(userIni, '用户配置')
  await rm(ini)
  const options = { executable: join(root, 'Bridge.exe'), packageDirectory: join(root, 'package'), libraryDirectory: join(root, 'XXMI') }
  // 保留正常的包布局，只破坏签名这一项，验证失败位置确实是验签。
  for (const name of ['d3d11.dll', 'd3dcompiler_47.dll', '3dmloader.dll']) await artifact(join(root, 'XXMI', name), 'not signed')
  // ZIP 中存在正确的文件名还不够；未过验签不得发布任务目录。
  await artifact(join(root, 'XXMI', 'Manifest.json'), '{"signatures":{}}')
  await artifact(join(root, 'package', 'Core', 'config.ini'), '[Constants]')
  await artifact(join(root, 'package', 'd3dx.ini'), '[Loader]')
  await artifact(options.executable, '不应复制的 Bridge')
  await assert.rejects(prepareMigoto({ paths, options }, paths.game), /签名无效/)
  const deployedBridge = readFile(paths.bridge)
  await assert.rejects(deployedBridge, { code: 'ENOENT' })
})

test('部署清单登记库、INI 和目录链接，不包含用户 Mod 文件', async t => {
  const paths = migotoPaths(await workspace(t), '42')
  await artifact(paths.ini)
  await artifact(join(paths.importer, 'Core', 'commands.ini'))
  await artifact(join(paths.libraries, 'd3d11.dll'))
  await artifact(join(paths.mods, 'personal.ini'))
  await symlink(paths.mods, join(paths.importer, 'Mods'))
  const record = await deploymentFiles(paths.task, 'WWMI')
  assert.deepEqual(record.installed, ['Importer/Core/commands.ini', 'Importer/Mods', 'Importer/d3dx.ini',
    'XXMI/d3d11.dll', 'bridge-config.json', 'deployment.json'])
  assert.ok(record.bridgeOutputs.includes('Importer/d3dcompiler_47.dll'))
})
