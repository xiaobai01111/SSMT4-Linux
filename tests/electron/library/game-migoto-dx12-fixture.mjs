// SSMT4_BRIDGE_CONFIG_TOML_V4
import { parse } from 'smol-toml'
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFile, readdir, writeFile } from 'node:fs/promises'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { setTimeout } from 'node:timers/promises'

// 此脚本通过 stdin 运行，夹具入口名在系统中仍然保留 .exe。
const pinned = '9f76b68a869246cd40b506d91acfc8ca7ead2dbce10239e3406f9eb5da94c9ad'
const mode = process.env.TEST_CASE
const unix = path => path.slice(2).replaceAll('\\', '/')

async function bridge([executable, flag, config, ...extra]) {
  assert.equal(executable, join(dirname(executable), 'ssmt4-bridge.exe'))
  assert.equal(flag, '--config')
  assert.deepEqual(extra, [])
  assert.equal(unix(config), join(dirname(executable), 'bridge-config.toml'))
  // 无需执行 PE，但仍通过收到的实际配置选择程序及工作目录。
  const content = await readFile(unix(config), 'utf8')
  const { schemaVersion, backend, game, environment, loader, identity, ...unused } = parse(content)
  assert.equal(loader.graphicsApi, backend)
  assert.ok(identity.gameId && environment.required.every(id => environment.enabled.includes(id)))
  assert.deepEqual([schemaVersion, backend, unused], [4, 'dx12', {}])
  const cwd = unix(game.cwd), entry = unix(game.executable)
  assert.equal(cwd, process.cwd())
  assert.equal(entry, join(cwd, 'fixture.exe'))
  if (mode === 'normal' || mode === 'adapter') {
    assert.equal(process.env.STEAM_COMPAT_INSTALL_PATH, cwd)
    assert.ok(process.env.PRESSURE_VESSEL_FILESYSTEMS_RO.split(':').includes(dirname(executable)))
  }
  const input = await readFile(entry)
  const result = spawnSync(process.execPath, ['--input-type=module', '-', '--fixture-game', ...game.args], {
    cwd, input, stdio: ['pipe', 'inherit', 'inherit'],
  })
  if (result.error) throw result.error
  // 失败场景要求兼容层拿到实际子进程结果，而不是拿到启动成功回执。
  process.exitCode = result.status ?? 1
}

async function assertIsolatedGame(args) {
  assert.notEqual(process.getuid(), 0)
  assert.notEqual(process.getgid(), 0)
  const status = await readFile('/proc/self/status', 'utf8')
  const mountInfo = await readFile('/proc/self/mountinfo', 'utf8')
  const library = await readFile('d3d12.dll')
  const config = await readFile('d3dx.ini', 'utf8')
  const mod = await readFile('Mods/opt-in.ini', 'utf8')
  assert.equal([...status.matchAll(/^Cap(?:Inh|Prm|Eff|Amb):\s+0+$/gm)].length, 4)
  assert.match(status, /^NoNewPrivs:\s+1$/m)
  assert.match(mountInfo, / - fuse\.mergerfs /)
  assert.deepEqual(args, ['space arg', '', '-fixture-d3d12'])
  assert.equal(process.env.WINEDLLOVERRIDES, 'wininet=b;d3d12,d3d12core,dxgi=n')
  assert.equal(createHash('sha256').update(library).digest('hex'), pinned)
  assert.match(config, /^target = fixture.exe$/m)
  if (mode === 'adapter') {
    // 删除加载器指令不能顺手抹掉绝区零的按键和着色器覆盖段。
    assert.doesNotMatch(config, /^(?:loader|require_admin)\s*=/m)
    assert.match(config, /^include_recursive = Mods$/m)
    assert.match(config, /^\[KeyToggleMods\]$/m)
    assert.match(config, /^\[ShaderRegexEnableTextureOverrides\]$/m)
  }
  assert.equal(mod, 'dx12 only')
  // 检查游戏真正看到的目录，宿主的传统 DX11 Mod 不能混入其中。
  const exposed = await readdir('Mods')
  assert.deepEqual(exposed.sort(), ['.Mods', 'opt-in.ini'])
  assert.deepEqual(await readdir('Mods/.Mods'), [])
  assert.equal(await readFile('ShaderFixes/example.txt', 'utf8'), 'shader')
  for (const path of ['d3dx.ini', 'Mods/opt-in.ini']) await assert.rejects(writeFile(path, 'not writable'))
}

async function game(args) {
  await assertIsolatedGame(args)
  // 停止时仍必须先通知游戏，挂载在信号处理函数运行期间继续有效。
  process.on('SIGTERM', () => {
    assert.match(readFileSync('d3dx.ini', 'utf8'), /^target = fixture.exe$/m)
    writeFileSync('term', 'view alive on SIGTERM')
  })
  // 只在存档确实写回后才发布启动标志，避免测试恰好读到旧存档。
  await writeFile('existing-save', 'updated').then(() => writeFile('started', 'view ready'))
  if (mode === 'stop') return setTimeout(9000)
  // 等待期间用于验证包装器先退出时实际游戏仍留在组内。
  while (!await readFile('continue').catch(error => { if (error.code !== 'ENOENT') throw error })) await setTimeout(20)
  const mod = await readFile('Mods/opt-in.ini', 'utf8')
  assert.equal(mod, 'dx12 only')
  if (mode === 'failure') process.exitCode = 7
  return writeFile('background-finished', 'view still alive after wrapper exit')
}

const args = process.argv.slice(2)
try {
  // 错误写入模拟进程的 stderr，退出码沿真实 cgroup 和兼容层监督链返回。
  if (args[0] === '--fixture-game') await game(args.slice(1))
  else await bridge(args)
} catch (cause) {
  throw new Error(`DX12 生命周期夹具失败（${args[0]}）`, { cause })
}
