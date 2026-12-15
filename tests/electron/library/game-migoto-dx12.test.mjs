import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import { mkdir, readFile, readlink, rm, symlink } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { dx12Environment } from '../fixtures/environment.mjs'
import { dx12Config, runDx12Scope } from './game-migoto-dx12-worker.mjs'
import { planGame } from '../fixtures/runtime.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { assertMissing, dx12Workspace as workspace, fixtureFile, readinessReport, windowsPath } from './game-runtime-files.mjs'

// 配置内的额外程序和提权标志都来自外部数据，不能成为测试子进程。
async function enableAdapter({ root, snapshot, profile }) {
  const source = join(root, 'package', 'd3dx.ini')
  const ini = '[Loader]\ntarget = external.exe\nloader = external.exe\nrequire_admin = true\n\n[Include]\ninclude_recursive = Mods\n'
  const sha256 = createHash('sha256').update(ini).digest('hex')
  await fixtureFile(source, ini)
  snapshot.dx12.adapter = { id: 'zzmidx12', version: 'V0.1.0', sha256 }
  snapshot.adapterIni = source
  profile.launch.migotoMode = 'zzmidx12'
  return { source, sha256, ini }
}

async function assertPreserved(path, expected) {
  const contents = await readFile(path, 'utf8')
  assert.equal(contents, expected, path)
}

function preview({ root, target, snapshot, profile }) {
  // 启动请求使用调用方标准解析的资料；空快照模拟 Rust 关闭全局开关。
  return planGame(root, { config: readLaunchRequest(profile), target, migoto: snapshot })
}

test('DX12 只将 Bridge 交给 Proton，配置保留原始参数，DX11 和普通启动仍走原路径', async t => {
  const data = await workspace(t)
  const { app, profile } = data
  const { windowsArgv, bridge, command } = await preview(data)
  assert.deepEqual(windowsArgv, [join(bridge.directory, 'ssmt4-bridge.exe'), '--config', windowsPath(bridge.path)])
  assert.deepEqual(command.slice(2), windowsArgv)
  assert.deepEqual(bridge.config, { schemaVersion: 4, backend: 'dx12',
    identity: { gameId: 'fixture-game', channel: '' },
    loader: { id: 'dx12', protocol: 'proxy', graphicsApi: 'dx12' },
    environment: { runtime: 'proton', required: ['dxvk', 'vkd3d'], enabled: ['dxvk', 'vkd3d'] },
    game: { executable: windowsPath(app), cwd: windowsPath(dirname(app)), args: ['space arg', '-keep=on', '', '-verified-d3d12'] } })
  // 预览不能暂存文件，DX12 参数不经过 DX11 的命令行拼接或 XXMI 配置。
  await assertMissing(bridge.path)
  // 只替换适配器指定的开关，名字相近的用户参数仍按字面传给游戏。
  const second = { ...data, snapshot: { ...data.snapshot, dx12: { ...data.snapshot.dx12, argument: '-force-d3d12' } } }
  assert.deepEqual((await preview(second)).bridge.config.game.args, ['space arg', '-keep=on', '', '-VERIFIED-D3D12=1', '-force-d3d12'])
  delete profile.launch.migotoMode
  // 已有游戏资料没选模式时保留 DX11 参数，但不再让 Windows 解释包管理指令。
  const legacy = (await preview(data)).bridge.config
  assert.equal(legacy.schemaVersion, 4)
  assert.equal(legacy.backend, 'dx11')
  assert.deepEqual(legacy.game.start_args, ['"space arg"', '-keep=on', '""', '-VERIFIED-D3D12=1', '-use-d3d11'])
  profile.launch.migotoMode = 'dx12'
  // 两级开关分别关闭时不消除用户原本选择的渲染参数。
  assert.deepEqual((await preview({ ...data, snapshot: undefined })).windowsArgv, [app, '-dx12', 'space arg', '-use-d3d11', '-keep=on'])
  profile.launch.migotoEnabled = false
  assert.deepEqual((await preview(data)).windowsArgv, [app, '-dx12', 'space arg', '-use-d3d11', '-keep=on'])
  // 保留的 Mod 设置不能绕过 Windows Bridge；任一级开关关闭时仍是普通原生启动。
  profile.launch.migotoEnabled = true
  profile.runtime.mode = 'native'
  for (const mode of ['dx11', 'dx12', 'zzmidx12']) {
    profile.launch.migotoMode = mode
    await assert.rejects(preview(data), /3DMigoto 需要 Proton/)
  }
  const ordinary = [app, '-dx12', 'space arg', '-use-d3d11', '-keep=on']
  // 全局关闭不下发快照，单游戏关闭则保留导入器登记；都不得改变普通启动参数。
  assert.deepEqual((await preview({ ...data, snapshot: undefined })).command, ordinary)
  profile.launch.migotoEnabled = false
  assert.deepEqual((await preview(data)).command, ordinary)
})

test('ZZMIDX12 由 Linux 选择适配包，同一个 Bridge 只收到本体、工作目录和参数', async t => {
  const data = await workspace(t)
  const { app, profile, snapshot, target } = data
  const { source, ini } = await enableAdapter(data)
  profile.launch.cwd = dirname(app)
  // 适配包只覆盖一项，Loader 清理照常进行，Include 保持原值。
  snapshot.toolSettings = { foreground: true }
  const adapter = await preview(data)
  assert.deepEqual(adapter.bridge.config, { schemaVersion: 4, backend: 'dx12',
    identity: { gameId: 'fixture-game', channel: '' },
    loader: { id: 'zzmidx12', protocol: 'adapter', graphicsApi: 'dx12' },
    environment: { runtime: 'proton', required: ['dxvk', 'vkd3d'], enabled: ['dxvk', 'vkd3d'] },
    game: { executable: windowsPath(app), cwd: windowsPath(dirname(app)), args: ['space arg', '-keep=on', '', '-verified-d3d12'] } })
  assert.equal(adapter.files.cwd, dirname(app))
  assert.equal(adapter.dx12.adapter.source, source)
  // 本体只进入交给 Bridge 的 TOML，不能成为 Proton 命令的第一个 Windows 程序。
  assert.equal(adapter.windowsArgv[0], join(adapter.bridge.directory, 'ssmt4-bridge.exe'))
  await assertMissing(adapter.bridge.root)
  const adapted = await dx12Config(adapter.dx12)
  assert.match(adapted, /check_foreground_window = 1/)
  assert.match(adapted, /\[Include\]\ninclude_recursive = Mods/)
  assert.doesNotMatch(adapted, /require_admin|hunting|optimizations/)
  await assertPreserved(source, ini)

  // 独立适配包损坏不影响用户明确选择的普通 ProjectBunny 模式。
  profile.launch.migotoMode = 'dx12'
  profile.launch.cwd = target.gameDir
  snapshot.adapterIni = undefined
  // 基础模式不借用适配器设置，覆盖已有 Hunting，并为未提供的节补入配置。
  snapshot.toolSettings = { hunting: 2, input: false, optimize: true, shortCircuit: false }
  const plain = await preview(data)
  const basic = await dx12Config(plain.dx12)
  assert.match(basic, /\[Hunting\]\nhunting = 2\n/)
  assert.match(basic, /\[Input\]\ninput = off\n/)
  assert.match(basic, /mod_runtime_optimizations = 1\nexpression_short_circuit = 0/)
  assert.doesNotMatch(basic, /hunting = 0|check_foreground_window/)
  assert.equal(plain.dx12.adapter, undefined)
  assert.deepEqual(plain.bridge.config.game.args, adapter.bridge.config.game.args)
  assert.equal(plain.bridge.config.game.cwd, windowsPath(target.gameDir))
})

test('ZZMIDX12 不忽略与本体目录不同的已保存工作目录', async t => {
  const data = await workspace(t)
  await enableAdapter(data)
  // 这个目录在游戏根内，但与嵌套 EXE 不同，正好会触发错误的配置搜索顺序。
  data.profile.launch.cwd = data.target.gameDir
  await assert.rejects(preview(data), /ZZMIDX12 工作目录必须是已登记本体所在目录/)
  const report = readinessReport(data.snapshot, data.profile.launch, data.target)
  assert.equal(report.ready, false)
  assert.match(report.checks.find(row => row.id === 'target').detail, /ZZMIDX12 工作目录必须是已登记本体所在目录/)
})

test('没有已登记后端或发行方通道证据时拒绝启动，不回退到 DX11', async t => {
  const data = await workspace(t)
  // 选择相同版本号和摘要也不能获得另一后端的执行资格。
  for (const dx12 of [undefined, { ...data.snapshot.dx12, importer: undefined }, { ...data.snapshot.dx12, importer: 'unregistered' }]) {
    await assert.rejects(preview({ ...data, snapshot: { ...data.snapshot, dx12 } }), /没有已验证登记/)
  }
  // 发行方启动链没有已验证的参数透传路径，不授予 DX12 直启。
  for (const route of [{ entry: 'C:/Publisher.exe' }, { prefixLauncher: { path: 'Publisher.exe' } }, { launcher: 'before.exe' }]) {
    await assert.rejects(preview({ ...data, target: { ...data.target, ...route } }), /没有已验证的 DX12 本体参数传递方式/)
  }
  data.profile.runtime.proton.disableD3d12 = true
  await assert.rejects(preview(data), /需要启用 DXVK、VKD3D 和 D3D12/)
})

test('ZZMIDX12 缺少有效登记或收据时拒绝启动，不切换导入器', async t => {
  const data = await workspace(t)
  await enableAdapter(data)
  const { snapshot, target } = data
  const { dx12 } = snapshot
  // 保留可用的 DLL，确保失败不能被错误报告为运行库缺失。
  for (const pin of [undefined, { ...dx12.adapter, id: 'projectbunny' }, { ...dx12.adapter, version: '../V0.1.0' },
    { ...dx12.adapter, sha256: [dx12.adapter.sha256] }]) {
    await assert.rejects(preview({ ...data, snapshot: { ...snapshot, dx12: { ...dx12, adapter: pin } } }), /没有已验证登记的 ZZMIDX12/)
  }
  for (const adapterIni of [undefined, 'd3dx.ini', join(data.root, 'different.ini')]) {
    await assert.rejects(preview({ ...data, snapshot: { ...snapshot, adapterIni } }), /请部署已登记版本的 ZZMIDX12/)
  }
  // 收据损坏的原始原因需要到达用户，不能变成笼统的未部署提示。
  const deploymentError = 'Receipt was not published'
  await assert.rejects(preview({ ...data, snapshot: { ...snapshot, deploymentError } }), /Receipt was not published/)
  await assert.rejects(preview({ ...data, target: { ...target, launcher: 'publisher.exe' } }), /没有已验证的 DX12 本体参数传递方式/)
})

test('保留本体旁的同名悬空链接并拒绝手动改选入口', async t => {
  const data = await workspace(t)
  // 冲突检测必须看见悬空链接，而不是只查成功跟随的文件。
  const link = join(dirname(data.app), 'D3D12.DLL')
  await symlink('missing', link)
  await assert.rejects(preview(data), /不会覆盖/)
  assert.equal(await readlink(link), 'missing')
  const other = join(data.root, 'Game name.exe')
  await fixtureFile(other, 'alternate')
  data.profile.launch.executable = other
  await assert.rejects(preview(data), /仅支持此游戏登记/)
})

test('Bridge 缺失时不以本体代替，暂存失败不移除其他所有者的路径', async t => {
  const data = await workspace(t)
  const { snapshot } = data
  const { options } = snapshot
  await assert.rejects(preview({ ...data, snapshot: { ...snapshot, options: { ...options, executable: '' } } }), /DX12 版 ssmt4-bridge\.exe/)
  const unused = await preview(data)
  const foreign = join(unused.bridge.root, 'unrelated')
  const created = await mkdir(unused.bridge.root, { recursive: true })
  assert.equal(created, unused.bridge.root)
  t.after(() => rm(unused.bridge.root, { recursive: true, force: true }))
  await fixtureFile(foreign, 'keep me')
  // 目录冲突和复制失败发生在解析挂载工具之前，不能清除其他所有者的文件。
  await assert.rejects(runDx12Scope(undefined, { plan: unused }), /无法独占创建 DX12 会话暂存目录/)
  const contents = await readFile(foreign, 'utf8')
  assert.equal(contents, 'keep me')
  const plan = await preview(data)
  await rm(options.executable)
  await assert.rejects(runDx12Scope(undefined, { plan }), /DX12 版 ssmt4-bridge\.exe/)
  await assertMissing(plan.bridge.root)
})

test('暂存内容改变后拒绝交给 Wine，游戏环境不能退回内置 D3D12', async t => {
  const data = await workspace(t)
  // 修改发生在规划前，检测的是启动真正交给 Wine 的暂存副本。
  await fixtureFile(data.snapshot.dx12Library, 'not the registered DLL')
  const plan = await preview(data)
  await assert.rejects(runDx12Scope(undefined, { plan }), /SHA-256 不匹配/)
  await assertMissing(plan.bridge.root)
  const env = { WINEDLLOVERRIDES: 'D3D12.DLL,wininet=b; *d3d12core=n,b;dxgi=;d3dcompiler_47=b', PROTON_USE_WINED3D: '1' }
  assert.deepEqual(dx12Environment(env), { WINEDLLOVERRIDES: 'wininet=b;d3dcompiler_47=b;d3d12,d3d12core,dxgi=n', PROTON_USE_WINED3D: '0' })
})

test('ZZMIDX12 在暂存时拒绝替换后的文件，不改动 INI 原件或游戏目录', async t => {
  const data = await workspace(t)
  const { source, ini } = await enableAdapter(data)
  const plan = await preview(data)
  // 同长替换能通过只查大小的实现，但不能复用预览前的摘要。
  const changed = ini.replace('target = external.exe', 'target = replaced.exe')
  await fixtureFile(source, changed)
  await assert.rejects(runDx12Scope(undefined, { plan }), /ZZMIDX12.*SHA-256 不匹配/)
  await assertPreserved(source, changed)
  await assertMissing(plan.bridge.root)
  for (const slot of ['d3dx.ini', 'd3d12.dll', 'Mods']) await assertMissing(join(dirname(data.app), slot))

  // 即使链接指向校验和正确的原件，也不得把它作为已发布包的文件。
  const original = join(dirname(source), 'original.ini')
  await fixtureFile(original, ini)
  await rm(source)
  await symlink(original, source)
  await assert.rejects(runDx12Scope(undefined, { plan }), /请部署已登记版本的 ZZMIDX12/)
  assert.equal(await readlink(source), original)
  await assertPreserved(original, ini)
  await assertMissing(plan.bridge.root)
})

test('缺少导入器时检查返回未就绪报告，不执行游戏或启动前脚本', async t => {
  const { root } = await workspace(t)
  const marker = join(root, 'launched'), script = join(root, 'pre.sh')
  await fixtureFile(script, `#!/bin/sh\ntouch "${marker}"\n`, 0o700)
  const report = readinessReport(null, { migotoMode: 'dx12', preScript: script })
  assert.equal(report.ready, false)
  assert.equal(report.checks.find(check => check.id === 'backend')?.status, 'missing')
  await assertMissing(marker)
})

test('DX12 依赖检查独立报告 Bridge 和已登记 DLL，不需要 XXMI', async t => {
  const { snapshot } = await workspace(t)
  const { options: { executable }, dx12Library } = snapshot
  await rm(executable)
  const checks = () => Object.fromEntries(readinessReport(snapshot).checks.map(row => [row.id, row.status]))
  const missing = checks()
  assert.equal(missing.bridge, 'missing')
  assert.equal(missing.projectbunny, 'verified')
  assert.equal(missing.libraries, undefined)
  await fixtureFile(executable, 'old')
  assert.equal(checks().bridge, 'missing')
  // 更换成可读但非登记内容的库：Bridge 就绪不应掩盖摘要失败。
  await Promise.all([fixtureFile(executable, 'SSMT4_BRIDGE_CONFIG_TOML_V4'), fixtureFile(dx12Library, 'changed')])
  const changed = checks()
  assert.equal(changed.bridge, 'verified')
  assert.equal(changed.projectbunny, 'missing')
})

test('ZZMIDX12 检查报告实际 INI 的摘要，独立于 ProjectBunny 库的摘要', async t => {
  const data = await workspace(t)
  const { source, sha256, ini } = await enableAdapter(data)
  const { snapshot, profile } = data
  const checks = (migoto = snapshot) => Object.fromEntries(readinessReport(migoto, profile.launch).checks.map(row => [row.id, row]))
  const verified = checks()
  // 报告的摘要必须来自实际读取的 INI，而不是从运行库检查复制。
  assert.deepEqual(verified.zzmidx12, { id: 'zzmidx12', status: 'verified', detail: sha256 })
  assert.equal(verified.projectbunny.status, 'verified')
  assert.equal(verified.libraries, undefined)

  const deploymentError = 'Receipt verification failed'
  assert.deepEqual(checks({ ...snapshot, deploymentError }).deployment,
    { id: 'deployment', status: 'missing', detail: deploymentError })
  const noReceipt = checks({ ...snapshot, adapterIni: undefined })
  assert.equal(noReceipt.zzmidx12.status, 'missing')
  assert.equal(noReceipt.projectbunny.status, 'verified')

  // 故意为过大文件提供匹配摘要，区分读取预算和摘要不匹配两种失败。
  const oversized = ini.padEnd(128 * 1024 + 1, ' ')
  const oversizedPin = { ...snapshot.dx12.adapter, sha256: createHash('sha256').update(oversized).digest('hex') }
  await fixtureFile(source, oversized)
  const bounded = checks({ ...snapshot, dx12: { ...snapshot.dx12, adapter: oversizedPin } })
  assert.equal(bounded.zzmidx12.status, 'missing')
  assert.equal(bounded.projectbunny.status, 'verified')
  const changed = ini.replace('external.exe', 'replaced.exe')
  await fixtureFile(source, changed)
  const badAdapter = checks()
  assert.equal(badAdapter.zzmidx12.status, 'missing')
  assert.match(badAdapter.zzmidx12.detail, /SHA-256 不匹配/)
  assert.equal(badAdapter.projectbunny.status, 'verified')

  // 反向组合也要独立报告：正确的适配包不能让已替换的代理 DLL 通过。
  await Promise.all([fixtureFile(source, ini), fixtureFile(snapshot.dx12Library, 'changed')])
  const badDll = checks()
  assert.equal(badDll.zzmidx12.detail, sha256)
  assert.equal(badDll.projectbunny.status, 'missing')
})

test('已下载的 DX12 资源不能代替部署，普通启动不受影响', async t => {
  const data = await workspace(t)
  const detail = '请先为当前模式部署资源。'
  data.snapshot.deploymentError = detail
  const report = readinessReport(data.snapshot)
  assert.equal(report.ready, false)
  assert.deepEqual(report.checks.find(check => check.id === 'deployment'), { id: 'deployment', status: 'missing', detail })
  await assert.rejects(preview(data), /请先为当前模式部署资源/)
  data.profile.launch.migotoEnabled = false
  const ordinary = await preview(data)
  assert.equal(ordinary.windowsArgv[0], data.app)
})

for (const adapter of [false, true]) {
  test(`DX12 实际挂载只显示启用包与着色器资源（适配器 ${adapter}）`, { skip: !process.env.SSMT4_DX12_SESSION_TEST }, async t => {
    const data = await workspace(t)
    if (adapter) await enableAdapter(data)
    // 在同一任务放入两个渲染模式的包，避免空目录让隔离断言误通过。
    const root = join(data.root, 'Game/42/Mod')
    const hidden = join(root, 'DX12/Mods/.Mods/Test.disable/hidden.ini')
    await fixtureFile(hidden, 'private')
    await fixtureFile(join(root, 'DX12/Mods/Active/ok.ini'), 'active')
    await fixtureFile(join(root, 'DX12/ShaderFixes/test.txt'), 'shader')
    await fixtureFile(join(root, 'DX11/Mods/dx11.ini'), 'dx11')
    const plan = await preview(data)
    const session = join(data.root, randomUUID().replaceAll('-', '')), receipt = join(data.root, 'observed')
    await fixtureFile(join(session, 'reserved'))
    // 会话内同时检查相对路径和用户目录的绝对路径，防止从另一入口读到禁用包。
    await fixtureFile(join(data.root, 'proton/proton'), `#!/usr/bin/bash
set -eu
shift
if [[ "$1" == *reg.exe ]]; then exit 0; fi
[[ $(<Mods/Active/ok.ini) == active && $(<ShaderFixes/test.txt) == shader ]]
[[ ! -e Mods/.Mods/Test.disable/hidden.ini && ! -e "$HIDDEN_MOD" && ! -e Mods/dx11.ini ]]
printf ok > "$RECEIPT"
`, 0o700)
    Object.assign(plan.env, { RECEIPT: receipt, HIDDEN_MOD: hidden })
    assert.deepEqual(await runDx12Scope(session, { plan, target: data.target }), { cleanup: true, failed: false })
    await assertPreserved(receipt, 'ok')
    // 退出后原件仍在，临时挂载没有向游戏本体写入目录。
    await assertPreserved(hidden, 'private')
    await assertMissing(join(dirname(data.app), 'Mods'))
    await assertMissing(join(dirname(data.app), 'ShaderFixes'))
  })
}
