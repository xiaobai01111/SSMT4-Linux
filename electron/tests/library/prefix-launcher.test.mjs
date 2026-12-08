import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { gameFiles } from '../../library/game-runtime/execute.mjs'
import { readLaunchRequest } from '../../library/game-runtime/request.mjs'

const prefixLauncher = { name: '星港中心', path: 'Program Files/Starport/StudioPortal.exe' }
const relative = 'drive_c/' + prefixLauncher.path
function file(path, contents = '') {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, contents, { mode: 0o700 })
  return path
}

function workspace(t) {
  const root = mkdtempSync(join(tmpdir(), 'ssmt4-prefix-launcher-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const target = { gameId: 'starport', channel: 'testing', entry: 'Dockyard.exe', gameDir: root, prefix: join(root, 'managed'), prefixLauncher }
  const session = join(root, randomUUID().replaceAll('-', ''))
  mkdirSync(session)
  // 使用同一正式 worker 入口核对路径、预览和实际交付；会话目录不与其他用例共享。
  function run(action, input) {
    const args = ['electron/library/game-runtime/worker.mjs', action, session]
    const env = { ...process.env, PATH: root + ':' + process.env.PATH }
    delete env.NODE_TEST_CONTEXT
    return JSON.parse(execFileSync(process.execPath, args, { env, input: JSON.stringify({ target, ...input }), encoding: 'utf8', stdio: 'pipe' }))
  }
  return { root, target, run, game: file(join(root, target.entry)) }
}

function recordUmu(root) {
  // 所选 Proton 提供工具登记，而运行器记录进程实际收到的值。
  file(join(root, 'toolmanifest.vdf')); file(join(root, 'proton'))
  file(join(root, 'umu-run'), `#!${process.execPath}
const call = JSON.stringify([process.env.WINEPREFIX, process.cwd(), ...process.argv.slice(2)])
require('node:fs').appendFileSync(process.env.TRACE, call + '\\n')`)
}

function received(log) {
  // 注册表和主程序是独立进程；每行分别保留它们收到的参数。
  return readFileSync(log, 'utf8').trim().split('\n').map(line => JSON.parse(line))
}

test('锁定 Prefix 的启动器是 UMU 的唯一程序参数，注册表仍按游戏本体设置', t => {
  const { root, target, run } = workspace(t)
  const prefix = join(root, 'draft prefix'), lockedPrefix = join(root, 'locked prefix'), log = join(root, 'received')
  const profile = { runtime: { proton: { version: 'custom', directory: root } }, launch: { prefix, env: [{ key: 'TRACE', value: log }] } }
  recordUmu(root)
  file(join(target.prefix, relative))
  // 自定义 Prefix 缺启动器时不能借用受管 Prefix，也不应执行注册表或游戏命令。
  assert.throws(() => run('launch', { profile }), /未找到“星港中心”。请在应用的游戏设置中下载启动器/)
  assert.equal(existsSync(log), false)
  const draftLauncher = file(join(prefix, relative))
  assert.deepEqual(run('paths', { profile }), { executable: draftLauncher, cwd: dirname(draftLauncher) })
  // 拿到 Rust 锁路径后不再使用预览草稿，即使两个目录中都有已安装的启动器。
  const launcher = file(join(lockedPrefix, 'pfx', relative))
  // 外层包装器保留游戏目录占位符，且不会向 Windows 启动器添加任何游戏参数。
  const wrapper = file(join(root, 'Custom Wrapper'), '#!/bin/sh\n[ "$1" = "$EXPECTED_GAME" ] || exit 64\nshift\nexec "$@"\n')
  profile.launch.args = `"${wrapper}" "\${GAME_DIR}" %command%`
  profile.launch.env.push({ key: 'EXPECTED_GAME', value: target.gameDir })
  profile.launch.cwd = root
  run('launch', { profile, lockedPrefix })
  const [registry, started] = received(log)
  assert.ok(registry.includes('HKCU\\Software\\Wine\\AppDefaults\\Dockyard.exe'))
  assert.deepEqual(started, [lockedPrefix, root, launcher])
})

test('手选入口必须匹配资源声明，不能指向安装包或游戏本体', t => {
  const { root, target, game, run } = workspace(t)
  const paths = (receipt, executable = '') => run('paths', { target: receipt, profile: { launch: { executable } } }).executable
  // 手选文件名大小写可不同，但错误选择不会退回到已安装的默认位置。
  const standard = file(join(target.prefix, relative)), chosen = file(join(root, 'custom', 'STUDIOPORTAL.EXE'))
  assert.equal(paths(target), standard)
  assert.equal(paths(target, chosen), chosen)
  const installer = file(join(root, 'InstallWizard.exe'))
  const linkedInstaller = join(root, 'StudioPortal.exe')
  symlinkSync(installer, linkedInstaller)
  for (const path of [installer, linkedInstaller, game, join(root, 'missing', 'StudioPortal.exe')]) {
    assert.throws(() => paths(target, path), /已安装的 StudioPortal\.exe/)
  }
  // 即便游戏入口与资源要求的启动器同名，也不能选择游戏本体。
  assert.throws(() => paths({ ...target, entry: chosen.slice(root.length + 1) }, chosen), /不要选择安装包或游戏本体/)
})

test('只有资源声明才分流，未声明的同一张收据仍直接启动游戏', t => {
  const { root, target, game, run } = workspace(t)
  file(join(target.prefix, relative))
  const { prefixLauncher: _removed, ...ordinary } = target
  for (const receipt of [ordinary, { ...ordinary, prefixLauncher: null }]) {
    assert.equal(run('paths', { target: receipt }).executable, game)
  }
  // 外部正文单独登记不授予受管下载权限，缺启动器也不能回退到真实存在的正文。
  const imported = { ...target, imported: true, prefix: join(root, 'private imported prefix') }
  assert.throws(() => run('paths', { target: imported }), /未找到“星港中心”。请按发行方说明/)
  // 仅在当前确实启用 3DMigoto 时冲突；非空 Windows 前置和游戏参数不能绕过启动器。
  file(join(root, 'toolmanifest.vdf')); file(join(root, 'proton'))
  const runtime = { proton: { version: 'custom', directory: root, pressureVessel: false } }
  const preview = input => run('preview', { profile: { runtime }, ...input })
  assert.match(preview({ migoto: {} }).command, /StudioPortal\.exe/)
  assert.throws(() => preview({ target: { ...target, launcher: 'Extra.exe' } }), /Windows 启动前置/)
  assert.throws(() => preview({ profile: { runtime, launch: { args: '-force-vulkan' } } }), /游戏启动参数/)
  assert.throws(() => preview({ profile: { runtime: { ...runtime, vkd3d: { forceDx12: true } } } }), /强制 DX12/)
  assert.throws(() => run('paths', { profile: { runtime: { mode: 'native' } } }), /需要 Proton/)
  // 缺省声明不限制已有的游戏参数，不因游戏 ID 或渠道值改变。
  assert.match(preview({ target: ordinary, profile: { runtime, launch: { args: '-force-vulkan' } } }).command, /Dockyard\.exe -force-vulkan/)
})

test('worker 拒绝越界的 Windows 路径和无效的资源声明', async t => {
  const { target } = workspace(t)
  const config = readLaunchRequest()
  const name = prefixLauncher.name
  const paths = ['../Main.exe', '/Main.exe', 'C:/Main.exe', 'C:\\Main.exe', '//host/Main.exe', 'bin//Main.exe',
    'bin/./Main.exe', 'bin/../Main.exe', 'bin./Main.exe', 'bin /Main.exe', 'Main.txt', '.exe',
    'CoM¹/StudioPortal.exe', 'NUL .exe', 'LPT9.txt/StudioPortal.exe', 'dir/StudioPortal.exe:Zone', 'line\n/StudioPortal.exe',
    '文'.repeat(86) + '/Main.exe']
  // 声明存在但无效时不能被当作缺省，也不能只依据 .exe 后缀接受。
  for (const declaration of [false, {}, { name: ' ', path: prefixLauncher.path }, ...paths.map(path => ({ name, path }))]) {
    await assert.rejects(gameFiles({ ...target, prefixLauncher: declaration }, config), /Prefix 启动器配置无效/)
  }
})

test('默认 Wine 路径中的链接不能跳出当前 C 盘或 Prefix', async t => {
  const { root, target } = workspace(t)
  const config = readLaunchRequest()
  // 使用同名前缀的兄弟目录，避免仅按字符串开头误判为子目录。
  const outside = join(root, 'managed-outside')
  file(join(outside, relative))
  mkdirSync(target.prefix)
  symlinkSync(join(outside, 'drive_c'), join(target.prefix, 'drive_c'))
  symlinkSync(outside, join(target.prefix, 'pfx'))
  await assert.rejects(gameFiles(target, config), /未找到“星港中心”/)
  // 即使 drive_c 在正确位置，内部的同名程序链接也不能指向 C 盘之外。
  const drive = join(target.prefix, 'drive_c')
  rmSync(drive)
  const linked = join(target.prefix, relative)
  mkdirSync(dirname(linked), { recursive: true })
  symlinkSync(file(join(target.prefix, 'StudioPortal.exe')), linked)
  await assert.rejects(gameFiles(target, config), /未找到“星港中心”/)
})

test('官方修复入口拒绝同一 Prefix 内的同名替代程序', async t => {
  const { target } = workspace(t)
  const exact = { ...target, publisherExact: true }, config = readLaunchRequest()
  const declared = join(target.prefix, relative)
  const other = file(join(target.prefix, 'drive_c/Other/StudioPortal.exe'))
  mkdirSync(dirname(declared), { recursive: true })
  symlinkSync(other, declared)
  await assert.rejects(gameFiles(exact, config), /未找到“星港中心”/)
  rmSync(declared)
  file(declared)
  assert.equal((await gameFiles(exact, config)).executable, declared)
})

test('C: 回执的路径查询、预览和 Proton 启动都使用受管前缀', t => {
  const { root, target: original, run } = workspace(t)
  const target = { ...original, entry: 'C:/Program Files/Example/Game.exe' }
  const entry = join('drive_c', target.entry.slice(3))
  const executable = file(join(target.prefix, entry)), cwd = dirname(executable)
  // 外部前缀也布置完全相同的入口，避免把错误回退掩盖成文件不存在。
  const custom = join(root, 'custom'), other = file(join(custom, entry)), log = join(root, 'received')
  const profile = { runtime: { proton: { version: 'custom', directory: root } },
    launch: { prefix: custom, executable: other, args: '"${PREFIX}"', env: [{ key: 'TRACE', value: log }] } }
  const input = { profile, target }
  recordUmu(root)
  // 即使保留旧启动器描述和同名外部程序，也以安装收据为准。
  assert.deepEqual(run('paths', input), { executable, cwd })
  const { command } = run('preview', input)
  assert.ok(command.includes(executable) && command.endsWith(target.prefix))
  // 错误的锁路径与原生模式都不能用已找到的入口绕开兼容层检查。
  assert.throws(() => run('preview', { ...input, lockedPrefix: custom }), /安装时的受管 Wine Prefix/)
  assert.throws(() => run('preview', { ...input, profile: { ...profile, runtime: { mode: 'native' } } }), /需要使用.*Proton/)
  // 旧关联不含 EXE 时仍可正常启动发行方程序，但不能把它当成模组目标。
  const modded = { ...profile, launch: { migotoEnabled: true } }
  assert.throws(() => run('preview', { ...input, profile: modded, migoto: {} }), /需要已登记且可读取的游戏本体 EXE/)
  assert.deepEqual(run('launch', { ...input, lockedPrefix: target.prefix }), { completed: true })
  const [registry, started] = received(log)
  assert.equal(registry[0], target.prefix)
  assert.deepEqual(started, [target.prefix, cwd, executable, target.prefix])
})

test('C: 回执不允许逃出受管前缀或回退到其他主程序', async t => {
  const { root, target: original } = workspace(t)
  const target = { ...original, entry: 'C:/Game.exe' }
  const outside = join(root, 'elsewhere'), driveOutside = join(outside, 'drive_c')
  const external = file(join(driveOutside, 'Game.exe'))
  const config = readLaunchRequest({ launch: { prefix: outside, executable: external } })
  const rejects = candidate => assert.rejects(gameFiles(candidate, config), /受管 Wine Prefix 内的游戏入口不可用/)
  // 主程序缺失时单独断言：不能因为外部同名程序可用而继续。
  await rejects(target)
  // 让所有链接都指向真实存在的同名程序；失败必须来自路径限制。
  symlinkSync(outside, target.prefix)
  await rejects(target)
  rmSync(target.prefix)
  mkdirSync(target.prefix)
  const drive = join(target.prefix, 'drive_c')
  symlinkSync(driveOutside, drive)
  await rejects(target)
  // 目录本身正确也不够，最后一级仍必须是登记位置上的文件。
  rmSync(drive)
  mkdirSync(drive)
  symlinkSync(external, join(drive, 'Game.exe'))
  await rejects(target)
  await rejects({ ...target, entry: 'C:/../../elsewhere/drive_c/Game.exe' })
})
