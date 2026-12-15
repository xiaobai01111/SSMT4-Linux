import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, readlinkSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fixture, preview } from './game-wwmi-dx12-fixture.mjs'
import { planGame } from '../fixtures/runtime.mjs'
import { launchEnvironment } from '../fixtures/environment.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'

test('手动 DX 选择同时约束普通直启和 Mod 启动，旧档案保留原兼容层偏好', async t => {
  const { profile, root, target, exe: app, snapshot } = await fixture(t)
  profile.runtime.vkd3d = { forceDx12: true }
  const plan = rendererArgument => planGame(root, { config: readLaunchRequest(profile), target, rendererArgument })
  // 缺少显式选择时，普通直启仍保留游戏原始参数，不能用默认 DX11 反向覆盖。
  profile.launch.migotoEnabled = false
  assert.deepEqual((await plan()).windowsArgv, [app, 'two words', '-dx11', '-dx12'])
  Object.assign(profile.launch, { forceRenderer: true, migotoMode: 'dx11', args: '-DX12 -force-vulkan -use-d3d11 --dx11=0 -keep' })
  const dx11 = await plan('-use-d3d11')
  assert.deepEqual(dx11.windowsArgv, [app, '-keep', '-use-d3d11'])
  assert.equal(dx11.config.runtime.proton.disableD3d12, true)
  assert.equal(profile.runtime.vkd3d.forceDx12, true)
  // 全局开关关闭时即使保留游戏开关，仍按普通直启排除另一版本。
  Object.assign(profile.launch, { migotoEnabled: true, migotoMode: 'wwmi-dx12' })
  profile.runtime.proton.disableD3d12 = true
  const dx12 = await plan('-use-d3d12')
  assert.deepEqual(dx12.windowsArgv, [app, '-keep', '-use-d3d12'])
  assert.equal(dx12.config.runtime.proton.disableD3d12, false)
  assert.equal(profile.runtime.proton.disableD3d12, true)
  const active = await preview({ root, target, snapshot, profile })
  assert.deepEqual(active.bridge.config.game.args, ['-keep', '-dx12'])
  // 不接收可拼接多个参数的字符串，缺失兼容组件也不能回落到另一版本。
  await assert.rejects(plan('-dx12 -bad'), /渲染参数/)
  profile.runtime.vkd3d.version = 'disabled'
  await assert.rejects(plan('-dx12'), /DXVK 和 VKD3D/)
})

// 旧档里的手写设置仍可运行，只有用户打开对应开关才覆盖宿主值。
test('运行环境预设覆盖宿主设置，不改动旧配置的行为', () => {
  const files = { prefix: '/Prefix', proton: '/Proton', cwd: '/Game' }
  const inherited = { DXVK_FILTER_DEVICE_NAME: 'host', DXVK_FILTER_DEVICE_UUID: 'abc',
    DXVK_CONFIG: 'dxvk.deviceFilter="host";dxvk.hud=fps', WINEDLLOVERRIDES: 'foo=n' }
  const old = readLaunchRequest({ runtime: { dxvk: { hud: 'fps,frametimes', gpuFilter: 'old' } } })
  const defaults = launchEnvironment({ config: old }, files, inherited).env
  assert.equal(defaults.DXVK_HUD, 'fps,frametimes')
  assert.equal(defaults.DXVK_FILTER_DEVICE_NAME, 'old')
  assert.equal(defaults.WINEDLLOVERRIDES, 'foo=n')
  assert.equal(defaults.STEAM_COMPAT_DATA_PATH, undefined)
  const config = readLaunchRequest({ runtime: { proton: { disableD3d12: true, gstreamer: false },
    dxvk: { hud: 'version,fps', async: true, disableGpuFilter: true }, vkd3d: { debug: 'trace' } } })
  const { env } = launchEnvironment({ config }, files, inherited)
  assert.equal(env.DXVK_HUD, 'version,fps')
  assert.equal(env.DXVK_ASYNC, '1')
  // 名称与 UUID 都可能继承自宿主；DXVK 读不到名称时，还会读配置文件。
  assert.equal(env.DXVK_FILTER_DEVICE_NAME, '')
  assert.equal(env.DXVK_FILTER_DEVICE_UUID, '')
  assert.equal(env.DXVK_CONFIG, 'dxvk.deviceFilter="host";dxvk.hud=fps;dxvk.deviceFilter=""')
  // 关闭 D3D12 时，Proton 原生覆盖和 VKD3D 扩展检测两条路径都需要处理。
  assert.equal(env.WINEDLLOVERRIDES, 'foo=n;d3d12,d3d12core=;winegstreamer=')
  assert.match(env.VKD3D_DISABLE_EXTENSIONS, /VK_EXT_robustness2,VK_KHR_robustness2/)
  assert.equal(env.VKD3D_DEBUG, undefined)
})

test('关闭容器后不需要 UMU，且不向游戏强加 DX12 参数', t => {
  const root = mkdtempSync(join(tmpdir(), 'ssmt4-runtime-switches-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const tool = join(root, 'Direct Proton'), prefix = join(root, 'prefix')
  const log = join(root, 'received'), executable = join(root, 'game.exe')
  mkdirSync(prefix)
  mkdirSync(tool)
  writeFileSync(executable, '')
  writeFileSync(join(tool, 'toolmanifest.vdf'), '')
  // 替身只记录实参；PATH 不含 UMU，预览和实际启动都必须选择直启路径。
  writeFileSync(join(tool, 'proton'), `#!${process.execPath}
const {appendFileSync} = require('node:fs');
const {STEAM_COMPAT_DATA_PATH, SteamGameId, FIXTURE_LOG} = process.env;
const received = JSON.stringify([STEAM_COMPAT_DATA_PATH, SteamGameId, ...process.argv.slice(2)]);
appendFileSync(FIXTURE_LOG, received + '\\n');
`, { mode: 0o700 })
  // 已选的独立 VKD3D 可能已卸载；关闭 D3D12 后不能因旧路径阻止启动。
  const profile = {
    runtime: { proton: { version: 'custom', directory: tool, pressureVessel: false, disableD3d12: true },
      vkd3d: { version: 'local:unavailable', forceDx12: true } },
    launch: { executable, prefix, env: [{ key: 'FIXTURE_LOG', value: log }] },
  }
  const input = JSON.stringify({ profile, lockedPrefix: prefix })
  const session = join(root, randomUUID().replaceAll('-', ''))
  mkdirSync(session)
  // 继承用户管理器连接，仅测试用 Proton 放在系统工具之前。
  function run(action) {
    const result = spawnSync(process.execPath, ['tests/electron/fixtures/worker.mjs', action, session], {
      input, encoding: 'utf8', env: { ...process.env, PATH: tool + ':' + process.env.PATH },
    })
    assert.ifError(result.error)
    assert.equal(result.status, 0, result.stderr)
    return JSON.parse(result.stdout)
  }
  assert.match(run('preview').command, /Direct Proton\/proton" waitforexitandrun/)
  // 预览不能改变 Wine 前缀；运行时仍须先用同一个 Proton 设置注册表。
  assert.throws(() => readlinkSync(join(prefix, 'pfx')), { code: 'ENOENT' })
  run('launch')
  assert.equal(readlinkSync(join(prefix, 'pfx')), '.')
  // 直接从被启动进程取证，不能用命令预览替代实际交付。
  const calls = readFileSync(log, 'utf8').trim().split('\n').map(line => JSON.parse(line))
  assert.equal(calls[0][3], 'C:\\windows\\system32\\reg.exe')
  assert.deepEqual(calls[1], [prefix, 'default', 'waitforexitandrun', executable])
})
