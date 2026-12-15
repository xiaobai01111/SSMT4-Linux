import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { readdir, symlink } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { runPayload } from '../fixtures/runtime.mjs'
import { checkAssets, stageSession, verifyOvertone, runDx12Scope } from './game-migoto-dx12-worker.mjs'
import { assertMissing, fixtureFile, fixtureIo, readinessReport, windowsPath } from './game-runtime-files.mjs'
import { assertFile, fixture, hash, preview } from './game-wwmi-dx12-fixture.mjs'

async function localRuntime(t) {
  // 同一游戏也有原版资源，故意保留它的配置以检查两个模式互不借用。
  const data = await fixture(t, { managed: true })
  const { snapshot, profile, root, task } = data
  profile.launch.migotoMode = 'overtone'
  profile.launch.args += ' -krqlv=hd -DX12'
  snapshot.overtone = { version: '26.1211.0', game: 'wuwa', argument: '-dx12', library: 'Example Game' }
  snapshot.overtone.compiler = { version: 'v1.10.2611', sha256: hash('compiler') }
  snapshot.overtoneCompiler = join(root, 'dxc', 'dxcompiler.dll')
  await fixtureFile(snapshot.overtoneCompiler, 'compiler')
  snapshot.overtoneFiles = join(root, 'local runtime')
  for (const name of ['dxgi', 'd3d12', 'start']) {
    await fixtureFile(join(snapshot.overtoneFiles, `overtone-${name}.dll`), name)
    snapshot.overtone[`${name}Sha256`] = hash(name)
  }
  // 文件内容只是测试标识。额外的工具或另一种游戏使用的库不应进入会话。
  await fixtureFile(join(snapshot.overtoneFiles, 'setup.exe'), 'unrelated')
  await fixtureFile(join(snapshot.overtoneFiles, 'overtone-d3d12-runtime.dll'), 'unrelated')
  const library = join(task, 'Mod/DX12/Overtone/Library/Example Game')
  await fixtureFile(join(library, 'Outfit/overtone.mod.toml'), 'player')
  return { ...data, library }
}

test('Overtone 预览和实际暂存仅使用已部署的三件套、编译器和独立任务库', async t => {
  const data = await localRuntime(t)
  data.snapshot.overtoneLanguage = 'zh-CN'
  const { task, library } = data
  const plan = await preview(data)
  const { dx12, bridge } = plan
  assert.equal(dx12.original, undefined)
  assert.equal(dx12.overtone.library, library)
  assert.deepEqual(bridge.config.game.args, ['two words', '-krqlv=hd', '-dx12'])
  // 预览不应创建暂存目录，实际复制才允许发布改名后的文件。
  await assertMissing(bridge.root)
  const stage = await stageSession(t, plan)
  assert.deepEqual((await fixtureIo(readdir, stage.runtime)).sort(), ['d3d12.dll', 'dxcompiler.dll', 'dxgi.dll', 'version.dll'])
  await assertFile(join(stage.runtime, 'dxcompiler.dll'), 'compiler')
  await assertFile(join(stage.runtime, 'version.dll'), 'start')
  await assertFile(join(stage.runtime, 'dxgi.dll'), 'dxgi')
  await assertFile(join(stage.runtime, 'd3d12.dll'), 'd3d12')
  // 不把任务库绑定到真实用户的漫游配置目录。
  await assertFile(join(stage.root, 'overtone/Roaming/Overtone/settings.ini'),
    `[Overtone]\r\nLanguage=zh-CN\r\n[Game.wuwa]\r\nLibrary=${windowsPath(library)}\r\n[Runtime.wuwa]\r\nLink=0\r\n`)
  await assertFile(join(task, 'Mod/DX12/Mods/visible.ini'), 'fixture')
  await assertMissing(join(data.body, 'dxgi.dll'))
})

test('Overtone 预检不借原版回执，源文件变化和 Mod 目录链接都会阻断', async t => {
  const data = await localRuntime(t)
  const { snapshot, profile, target, library } = data
  // 沿用预检子进程，只判断指定依赖，宿主可以没有 Vulkan 设备。
  const report = () => readinessReport(snapshot, profile.launch, target).checks
  const checks = report()
  assert.equal(checks.find(item => item.id === 'overtone').status, 'verified')
  assert.ok(!checks.some(item => ['wwmiDx12', 'reshade', 'projectbunny'].includes(item.id)))
  const { dx12 } = await preview(data)
  // 使用预览前的摘要验证新内容，不能依靠部署或检查已经成功。
  await fixtureFile(join(snapshot.overtoneFiles, 'overtone-start.dll'), 'changed')
  await assert.rejects(verifyOvertone(dx12.overtone), /SHA-256/)
  assert.equal(report().find(item => item.id === 'overtone').status, 'missing')
  await fixtureIo(symlink, data.body, join(library, 'Outfit/linked'))
  await assert.rejects(checkAssets(library), /链接/)
})

test('Overtone 缺少编译器、缓存被替换或游戏已有同名文件时阻断启动', async t => {
  const data = await localRuntime(t)
  const { snapshot, body } = data
  const { dx12 } = await preview(data)
  const missing = { ...snapshot, overtoneCompiler: undefined }
  await assert.rejects(preview({ ...data, snapshot: missing }), /DirectX Shader Compiler/)
  // 原有三件套仍然正确也不能掩盖独立依赖被替换。
  await fixtureFile(snapshot.overtoneCompiler, 'changed')
  await assert.rejects(verifyOvertone(dx12.overtone), /dxcompiler.dll.*SHA-256/)
  await fixtureIo(symlink, 'missing', join(body, 'DxCompiler.DLL'))
  await assert.rejects(preview(data), /DxCompiler.DLL/)
})

test('Overtone 拒绝旧登记、错选模式、部署缺失及入口旁大小写冲突', async t => {
  const data = await localRuntime(t)
  const { snapshot, body } = data
  const plan = fields => preview({ ...data, snapshot: { ...snapshot, ...fields } })
  await assert.rejects(plan({ overtone: undefined, dx12Status: { importer: 'wwmi-dx12-rt' } }), /未登记/)
  await assert.rejects(plan({ capabilities: [{ mode: 'wwmi-dx12' }] }), /未登记/)
  await assert.rejects(plan({ overtoneFiles: undefined }), /部署/)
  await assert.rejects(plan({ overtone: { ...snapshot.overtone, library: '../Mods' } }), /未登记/)
  // 悬空链接同样占用 Wine 可见的名称，不允许挂载遮蔽它。
  await fixtureIo(symlink, 'missing', join(body, 'VeRsIoN.DlL'))
  await assert.rejects(preview(data), /VeRsIoN.DlL/)
  // 原版不占用 version.dll，切换回来仍能正常生成计划。
  data.profile.launch.migotoMode = 'wwmi-dx12'
  assert.ok((await preview(data)).dx12.original)
})

test('Overtone 只给游戏命令设置会话环境，不改变注册表进程和用户的其他 DLL 选择', async t => {
  const data = await localRuntime(t)
  const plan = await preview(data)
  const receipt = join(data.root, 'game-env')
  // 只执行夹具中的 shell 来捕获环境，不加载游戏、Bridge 或 DLL。
  await fixtureFile(join(data.tool, 'proton'), `#!/bin/sh
shift
case "$1" in *reg.exe) test "$OVERTONE_HOME" = "inherited"; exit $?;; esac
test "$1" = "$BRIDGE" || exit 1
printf '%s\\n%s' "$OVERTONE_HOME" "$WINEDLLOVERRIDES" > "$RECEIPT"
`, 0o700)
  // Wine 同一规则可能包含多个库，未被接管的条目必须保留。
  Object.assign(plan.env, { RECEIPT: receipt, BRIDGE: plan.bridge.argv[0], OVERTONE_HOME: 'inherited',
    WINEDLLOVERRIDES: '*Version.DLL,wininet=b;DXGI=n,b;d3d12=b;d3dcompiler_47=b' })
  await runPayload(plan, { target: data.target }, {})
  await assertFile(receipt, windowsPath(join(plan.bridge.root, 'overtone')) + '\nwininet=b;d3dcompiler_47=b;d3d12,d3d12core,dxgi=n;version=n,b')
  assert.equal(plan.env.OVERTONE_HOME, 'inherited')
})

test('Overtone 真实挂载仅在会话内提供三个代理和编译器，退出后保留普通游戏写入', { skip: !process.env.SSMT4_DX12_SESSION_TEST }, async t => {
  const data = await localRuntime(t)
  const plan = await preview(data)
  const session = join(data.root, randomUUID().replaceAll('-', ''))
  await fixtureFile(join(session, 'reserved'))
  // 通过真实的挂载和进程组启动文本夹具。只读取占位内容，不运行第三方二进制。
  await fixtureFile(join(data.tool, 'proton'), `#!/usr/bin/bash
set -eu
shift
if [[ "$1" == *reg.exe ]]; then exit 0; fi
cd "$BODY"
[[ $(<dxgi.dll) == dxgi && $(<d3d12.dll) == d3d12 && $(<version.dll) == start && $(<dxcompiler.dll) == compiler ]]
[[ ! -e d3dx.ini && ! -e Mods && ! -e ReShade.ini && ! -e setup.exe ]]
[[ -s "$HOME_IN_SESSION/Roaming/Overtone/settings.ini" ]]
printf ok > proof
`, 0o700)
  Object.assign(plan.env, { BODY: data.body, HOME_IN_SESSION: join(plan.bridge.root, 'overtone') })
  assert.deepEqual(await runDx12Scope(session, { plan, target: data.target }), { cleanup: true, failed: false })
  // 真实游戏目录必须只留下模拟的正常写入。
  await assertFile(join(data.body, 'proof'), 'ok')
  for (const name of ['dxgi.dll', 'd3d12.dll', 'version.dll', 'dxcompiler.dll']) await assertMissing(join(data.body, name))
  await assertMissing(plan.bridge.root)
})

test('Overtone 使用工具语言和开发者模式，保留玩家库与固定的会话目录', async t => {
  const data = await localRuntime(t)
  data.snapshot.overtoneLanguage = 'zh-CN'
  // 选择与界面相反的语言，避免把启动器默认值当成专属配置已生效。
  data.snapshot.toolSettings = { language: 'en', developer: true }
  const stage = await stageSession(t, await preview(data))
  await assertFile(join(stage.root, 'overtone/Roaming/Overtone/settings.ini'),
    `[Overtone]\r\nLanguage=en\r\nDeveloper=1\r\n[Game.wuwa]\r\nLibrary=${windowsPath(data.library)}\r\n[Runtime.wuwa]\r\nLink=0\r\n`)
  await assertFile(join(data.library, 'Outfit/overtone.mod.toml'), 'player')
})
