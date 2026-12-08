import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { chmod, mkdir, mkdtemp, open, readFile, realpath, rm, symlink } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import test from 'node:test'
import { runPayload } from '../../library/game-runtime/execute.mjs'
import { checkMigoto } from '../../library/game-runtime/migoto-check.mjs'
import { windowsPath } from '../../library/game-runtime/migoto.mjs'
import { readLaunchRequest } from '../../library/game-runtime/request.mjs'
import { reshadeHost } from '../../library/game-runtime/reshade-addon.mjs'
import { addonName, originalId, originalPackage, stageOriginal, verifyOriginalPackage } from '../../library/game-runtime/wwmi-dx12.mjs'
import { assertMissing, fixtureFile, fixtureIo } from './game-runtime-files.mjs'
import { assertFile, engineContent, enginePath, fixture, hash, host, overrides, preview, reshadeBytes, reshadeRuntimeSha256 } from './game-wwmi-dx12-fixture.mjs'

const checkReshade = async data => (await checkMigoto(data.root, { config: readLaunchRequest(data.profile), target: data.target, migoto: data.snapshot }))
  .checks.find(row => row.id === 'reshade')

// 直接走实际的暂存入口，不让测试自己组装一个看似正确的会话目录。
async function managedStage(plan, root) {
  const dir = await mkdtemp(join(root, 'stage-'))
  const stage = { root: dir, runtime: await mkdtemp(join(dir, 'runtime-')) }
  await stageOriginal(plan.dx12, stage, plan.files)
  return { base: join(dir, 'reshade'), body: join(stage.runtime, 'Binaries/Win64'), root: dir }
}

for (const custom of [false, true]) test(`原版只交给 Bridge，暂存官方数据与已启用 Mods，保留 ReShade 设置（自定义插件目录：${custom}）`, async t => {
  const data = await fixture(t)
  const customPath = join(data.root, 'My Addons')
  // 分别保留原目录的 INI、玩家的独立插件目录，两者都不能被暂存过程改写。
  const config = `[ADDON]\nAddonPath=${windowsPath(customPath)}\nOther=preserve\n`
  if (custom) {
    await fixtureFile(join(customPath, 'existing.addon'), 'user-owned')
    await fixtureFile(join(data.body, 'ReShade.ini'), config)
  } else await fixtureFile(join(data.body, 'ReShade.ini'), '')
  const plan = await preview(data)
  assert.deepEqual(plan.bridge.config, { schemaVersion: 2, backend: 'dx12',
    game: { executable: windowsPath(data.exe), cwd: windowsPath(data.body), args: ['two words', '-dx12'] } })
  // Proton 的命令行只应出现 Bridge；游戏和用户参数保存在它的 v2 配置里。
  assert.deepEqual(plan.windowsArgv, [plan.bridge.argv[0], '--config', windowsPath(plan.bridge.path)])
  assert.equal(plan.dx12.library, undefined)
  // 原版不用 ProjectBunny 的 D3D12 代理；验证独立的数据和插件可见路径。
  const root = await mkdtemp(join(data.root, 'stage-'))
  const stage = { root, runtime: await mkdtemp(join(root, 'runtime-')) }
  await stageOriginal(plan.dx12, stage, plan.files)
  const addon = join(custom ? join(stage.root, 'addon-added') : stage.runtime, addonName)
  await assertFile(addon, /plugin fixture/)
  await assertFile(join(stage.runtime, 'wwmi_dx12.ini'), /wwmi_dir = Z:/, 'utf16le')
  // 通过真实路径区分玩家已启用包和同级禁用库，而不只检查文件名。
  assert.equal(await realpath(join(stage.root, 'WWMI/Mods/visible.ini')), join(data.task, 'Mod/visible.ini'))
  await assertMissing(join(stage.root, 'WWMI/Mods/disabled.ini'))
  await assertMissing(join(data.body, addonName)); await assertMissing(join(data.body, 'wwmi_dx12.ini'))
  if (custom) {
    // 自定义目录用私有配置才能对其他插件透明；离开会话后不应留下新插件。
    await assertFile(join(data.body, 'ReShade.ini'), config)
    const sessionConfig = await readFile(join(stage.root, 'reshade-session.ini'), 'utf8')
    assert.ok(sessionConfig.includes(windowsPath(join(stage.root, 'addon-view'))))
    await assertMissing(join(customPath, addonName))
  }
})

test('RT 登记、其他游戏、缺包或缺现有 ReShade 都不能降级为启动游戏', async t => {
  const data = await fixture(t), snapshot = data.snapshot
  // 模式不受支持与安装材料缺失是不同错误，但两者都不应生成降级启动计划。
  await assert.rejects(preview({ ...data, snapshot: { ...snapshot, wwmiDx12: undefined, dx12Status: { importer: 'wwmi-dx12-rt' } } }), /未登记原版/)
  await assert.rejects(preview({ ...data, snapshot: { ...snapshot, importer: 'zzmi' } }), /未登记原版/)
  await assert.rejects(preview({ ...data, snapshot: { ...snapshot, wwmiDx12Files: undefined } }), /下载并部署原版/)
  // 上次游戏的日志、旧版和受限构建都不能当成本次准备成功的证据。
  await rm(join(data.body, 'ReShade.log')); await assert.rejects(preview(data), /ReShade 6.8/)
  await host(data, { full: false }); await assert.rejects(preview(data), /ReShade 6.8/)
  await host(data, { version: '6.7.3' }); await assert.rejects(preview(data), /ReShade 6.8/)
  await host(data, { exe: data.snapshot.options.executable }); await assert.rejects(preview(data), /ReShade 6.8/)
  await host(data); await fixtureFile(join(data.body, 'ReShade.ini'), '[ADDON]\nDisabledAddons=wwmi-dx12@wwmi_dx12.addon64')
  await assert.rejects(reshadeHost(data.exe, data.target.prefix), /已在 ReShade 中禁用/)
  await assertMissing(join(data.body, 'wwmi_dx12.ini'))
})

test('依赖报告区分实测插件、WWMI 数据和 ReShade，不报告画面加载成功', async t => {
  const data = await fixture(t)
  const request = { config: readLaunchRequest(data.profile), target: data.target, migoto: data.snapshot }
  const report = await checkMigoto(data.root, request)
  // 逐项断言可用证据：即使夹具没有可用显卡，已核验的插件也不该被误报缺失。
  const item = id => report.checks.find(row => row.id === id)
  assert.equal(item('wwmiDx12').detail, data.snapshot.wwmiDx12.runtimeSha256)
  assert.equal(item('wwmi').detail, data.core)
  assert.deepEqual(item('reshade'), { id: 'reshade', status: 'verified', detail: '6.8.0.2026' })
  assert.equal(item('projectbunny'), undefined)
})

test('本次发布前复核插件和依赖的相同字节；不允许符号链接或工作区冲突', async t => {
  const data = await fixture(t), pkg = originalPackage(data.snapshot)
  const shader = join(pkg.root, 'wwmi_dx12/IbVbHash.cso')
  // 原件可能在安装后改变；即使同一文件名指向可读文件，链接也必须拒绝。
  await fixtureFile(shader, 'changed after package install'); await assert.rejects(verifyOriginalPackage(pkg), /SHA-256/)
  await rm(shader); await symlink(join(pkg.root, addonName), shader); await assert.rejects(verifyOriginalPackage(pkg), /SHA-256/)
  await fixtureFile(join(data.body, 'WWMI_DX12.INI'), 'preserved')
  // Wine 名称不区分大小写；拒绝后保留原有文件及其内容。
  await assert.rejects(preview(data), /不会覆盖/)
  await assertFile(join(data.body, 'WWMI_DX12.INI'), 'preserved')
})

test('托管完整版无需已有日志，暂存已验证的代理、插件、数据和独立配置路径', async t => {
  const data = await fixture(t, { managed: true })
  // 游戏曾经运行与否不影响托管库的可用性；后续旧日志仍不可被当作待覆盖文件。
  await fixtureFile(enginePath(data), engineContent)
  await assertMissing(join(data.body, 'ReShade.log'))
  assert.deepEqual(await checkReshade(data), { id: 'reshade', status: 'verified', detail: '6.9.1' })
  const plan = await preview(data)
  await fixtureFile(join(data.body, 'ReShade.log'), 'previous log')
  assert.deepEqual(plan.windowsArgv, [plan.bridge.argv[0], '--config', windowsPath(plan.bridge.path)])
  const stage = await managedStage(plan, data.root)
  const library = await readFile(join(stage.body, 'dxgi.dll'))
  assert.equal(hash(library), reshadeRuntimeSha256)
  await assertFile(join(stage.body, 'ReShade.ini'), `[INSTALL]\nBasePath=${windowsPath(stage.base)}\n`)
  await assertFile(join(stage.base, 'ReShade.ini'), /^.*IntermediateCachePath=cache.*SavePath=\./s)
  await assertFile(join(stage.base, addonName), /plugin fixture/)
  await assertFile(join(stage.body, 'wwmi_dx12/IbVbHash.cso'), 'shader data')
  await assertFile(join(stage.body, 'wwmi_dx12.ini'), /wwmi_dir = Z:/, 'utf16le')
  assert.equal(await realpath(join(stage.root, 'WWMI/Mods/visible.ini')), join(data.task, 'Mod/visible.ini'))
  await assertMissing(join(stage.root, 'WWMI/Mods/disabled.ini'))
  assert.equal(await realpath(join(stage.root, 'WWMI/ShaderFixes')), join(data.task, 'ShaderFixes'))
  // 同一份原始配置只借给私有副本，不能连同原日志一起搬出玩家目录。
  await assertFile(join(stage.base, 'Engine.ini'), engineContent)
  await assertFile(enginePath(data), engineContent)
  await assertFile(join(data.body, 'ReShade.log'), 'previous log')
  await assertMissing(join(data.body, 'dxgi.dll'))
  await assertMissing(join(data.body, 'ReShade.ini'))
  await assertMissing(join(data.target.prefix, 'dxgi.dll'))
})

test('托管库损坏、链接、下载失败或配置冲突时拒绝，不切换到手动 ReShade', async t => {
  const data = await fixture(t, { managed: true })
  const plan = await preview(data), library = data.snapshot.reshadeLibrary
  {
    await using file = await open(library, 'r+')
    const { bytesWritten } = await file.write('!', 0)
    assert.equal(bytesWritten, 1)
  }
  // 预览通过后换成相同大小的内容，真正的会话仍须拒绝。
  await assert.rejects(managedStage(plan, data.root), /SHA-256/)
  assert.match((await checkReshade(data)).detail, /SHA-256/)
  await assert.rejects(preview(data), /SHA-256/)
  // 依次改变长度、文件身份和收据；有手动 ReShade 也不能替代托管来源。
  await fixtureFile(library, 'truncated')
  await assert.rejects(preview(data), /SHA-256/)
  await rm(library)
  await symlink(await fixtureFile(join(data.root, 'elsewhere.dll'), reshadeBytes), library)
  await assert.rejects(preview(data), /含链接.*ReShade64\.dll/)
  data.snapshot.deploymentError = '托管下载收据已失效。'
  await host(data)
  await assert.rejects(preview(data), /托管下载收据已失效/)
  delete data.snapshot.deploymentError
  await rm(join(data.body, 'dxgi.dll'))
  const existing = join(data.body, 'reSHADE.INI')
  await fixtureFile(existing, '[INSTALL]\nBasePath=C:/existing-user-data\n')
  await assert.rejects(preview(data), /reSHADE.INI.*不会覆盖/)
  await assertFile(existing, '[INSTALL]\nBasePath=C:/existing-user-data\n')
})

test('受管依赖检测和暂存都拒绝有冲突、链接或不可读的 Engine.ini', async t => {
  const data = await fixture(t, { managed: true }), path = enginePath(data)
  const plan = await preview(data)
  const reject = async reason => {
    const check = await checkReshade(data)
    assert.equal(check.status, 'missing')
    assert.match(check.detail, reason)
    await assert.rejects(managedStage(plan, data.root), reason)
  }
  // 计划后另一个程序仍可能改变游戏目录，预检不能替代暂存时的检查。
  await fixtureFile(path, engineContent)
  const duplicate = join(dirname(path), 'ENGINE.INI')
  await fixtureFile(duplicate, 'user')
  await reject(/大小写冲突.*Engine\.ini/)
  await assertFile(duplicate, 'user'); await rm(duplicate)
  // root 不受普通文件读权限约束；桌面用户必须拿到实际的拒绝原因。
  if (process.getuid() !== 0) {
    await chmod(path, 0)
    await reject(/EACCES.*Engine\.ini/)
    await chmod(path, 0o600)
  }
  await assertFile(path, engineContent)
  // 悬空链接不等于配置不存在，不能借合法的空文件分支放行。
  await rm(path); await symlink(join(data.root, 'missing'), path)
  await reject(/链接.*Engine\.ini/)
  await rm(path); await fixtureIo(mkdir, path)
  await reject(/不是普通文件.*Engine\.ini/)
})

test('原版部署离线核对托管包、ReShade 和普通 WWMI 核心，不需要手动安装 ReShade', async t => {
  const { snapshot, body } = await fixture(t, { managed: true })
  const worker = fileURLToPath(new URL('../../library/game-runtime/worker.mjs', import.meta.url))
  const deploy = input => {
    const snapshot = JSON.stringify({ ...input, mode: originalId })
    const result = spawnSync(process.execPath, [worker, 'deploy-migoto'], {
      input: snapshot, encoding: 'utf8', env: { ...process.env, PATH: '' },
    })
    if (result.error) throw new Error('无法启动原版 WWMI 离线部署助手', { cause: result.error })
    return result
  }
  const verified = deploy(snapshot)
  assert.equal(verified.status, 0, verified.stderr)
  await assertMissing(join(body, 'ReShade.log'))
  const noCore = deploy({ ...snapshot, wwmiCoreDirectory: undefined })
  assert.notEqual(noCore.status, 0)
  assert.match(noCore.stderr, /部署包含 d3dx\.ini 和 Core\/WWMI/)
  await fixtureFile(snapshot.reshadeLibrary, 'corrupted')
  const damaged = deploy(snapshot)
  assert.notEqual(damaged.status, 0)
  assert.match(damaged.stderr, /ReShade.*SHA-256/)
})

test('仅托管 Proton 游戏命令覆盖 DXGI，普通入口仍忽略托管库及其损坏状态', async t => {
  const data = await fixture(t, { managed: true })
  // 先冻结托管启动，再移除库，验证普通启动不受该库的有效性约束。
  const managed = await preview(data)
  await rm(data.snapshot.reshadeLibrary)
  // 全局关闭时 Rust 不发快照；单游戏关闭时也不能使用尚在内存中的旧快照。
  const globalOff = await preview({ ...data, snapshot: undefined })
  data.profile.launch.migotoEnabled = false
  const gameOff = await preview(data)
  const receipt = join(data.root, 'payload-env')
  // 注册表帮助进程必须保留用户覆盖值；只有游戏进程可使用私有 DXGI。
  await fixtureFile(join(data.tool, 'proton'), `#!/bin/sh
shift
case "$1" in *reg.exe) test "$WINEDLLOVERRIDES" = "$USER_OVERRIDES"; exit $?;; esac
test "$1" = "$ENTRY" && test ! -e dxgi.dll && test ! -e ReShade.ini || exit 1
test "$RESHADE_BASE_PATH_OVERRIDE" = "$BASE_OVERRIDE" || exit 1
printf '%s' "$WINEDLLOVERRIDES" > "$RECEIPT"
`, 0o700)
  Object.assign(managed.env, { RECEIPT: receipt, ENTRY: managed.bridge.argv[0], USER_OVERRIDES: overrides,
    RESHADE_BASE_PATH_OVERRIDE: 'user-choice', BASE_OVERRIDE: windowsPath(join(managed.bridge.root, 'reshade')) })
  await runPayload(managed, { target: data.target }, {})
  await assertFile(receipt, 'wininet=b;d3d12=b;d3dcompiler_47=b;dxgi=n')
  for (const ordinary of [gameOff, globalOff]) {
    await rm(receipt)
    Object.assign(ordinary.env, { RECEIPT: receipt, ENTRY: data.exe, USER_OVERRIDES: overrides,
      RESHADE_BASE_PATH_OVERRIDE: 'user-choice', BASE_OVERRIDE: 'user-choice' })
    await runPayload(ordinary, { target: data.target }, {})
    await assertFile(receipt, overrides)
  }
})
