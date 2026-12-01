import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, readlinkSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { launchEnvironment } from '../../library/game-runtime/environment.mjs'
import { readLaunchRequest } from '../../library/game-runtime/request.mjs'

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
    const result = spawnSync(process.execPath, ['electron/library/game-runtime/worker.mjs', action, session], {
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
