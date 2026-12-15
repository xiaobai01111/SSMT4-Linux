import assert from 'node:assert/strict'
import { runDx12Scope } from './game-migoto-dx12-worker.mjs'
import { mkdtemp, readFile, symlink } from 'node:fs/promises'
import { join } from 'node:path'
import test from 'node:test'
import { planGame, runPayload } from '../fixtures/runtime.mjs'
import { verifyDx12Runtime } from '../fixtures/migoto-check.mjs'
import { migotoPaths } from '../fixtures/migoto-layout.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { verifyGraphicsLayer } from '../fixtures/options.mjs'
import { assertMissing, dx12Workspace, fixtureFile, fixtureIo, fixtureWorkspace } from './game-runtime-files.mjs'
import { host } from './game-wwmi-dx12-fixture.mjs'

// 使用已有的只读 PE 文件头夹具，测试不会加载任何 DLL。
async function workspace(t) {
  const root = await fixtureWorkspace(t, 'ssmt4-runtime-graphics-')
  const proton = join(root, 'tool')
  const wine = join(proton, 'files/lib/wine')
  await host({ body: root, exe: join(root, 'game.exe') })
  const image = await fixtureIo(readFile, join(root, 'dxgi.dll'))
  return { root, proton, wine, image }
}

test('预检要求同一架构目录下的完整组件，优先分架构布局', async t => {
  const { proton, wine, image } = await workspace(t)
  const modern = join(wine, 'dxvk/x86_64-windows')
  const legacy = join(proton, 'files/lib64/wine/dxvk')
  // 预检必须走正式的 Rust 文件查询，不能依赖本机已安装的 DXVK。
  const check = () => verifyGraphicsLayer(proton, 'dxvk')
  // 两个布局中的半套组件无法拼成完整的 64 位图形层。
  await fixtureFile(join(legacy, 'dxgi.dll'), image)
  await fixtureFile(join(modern, 'd3d11.dll'), image)
  await assert.rejects(check(), /内置 64 位图形组件/)
  await fixtureFile(join(legacy, 'd3d11.dll'), image)
  assert.equal(await check(), legacy)
  await fixtureFile(join(modern, 'dxgi.dll'), image)
  assert.equal(await check(), modern)
})

test('实际 DX12 会话同时核对两层 DLL 和宿主 Vulkan 探测结果', async t => {
  const { proton, wine, image } = await workspace(t)
  const runtime = { files: { proton, graphics: {} } }
  const check = () => verifyDx12Runtime(runtime, 'available')
  await assert.rejects(verifyDx12Runtime(runtime, 'unavailable'), /Vulkan/)
  // DXVK 可读并不能代替 VKD3D，ARM64 的 PE32+ 魔数同样不能证明 x64 可加载。
  for (const name of ['dxgi.dll', 'd3d11.dll']) await fixtureFile(join(wine, 'dxvk/x86_64-windows', name), image)
  const folder = join(wine, 'vkd3d-proton/x86_64-windows')
  await fixtureFile(join(folder, 'd3d12.dll'), image)
  const arm64 = Buffer.from(image)
  arm64.writeUInt16LE(0xaa64, arm64.readUInt32LE(60) + 4)
  await fixtureFile(join(folder, 'd3d12core.dll'), arm64)
  await assert.rejects(check(), /d3d12core\.dll/)
  await fixtureFile(join(folder, 'd3d12core.dll'), image)
  await check()
})

test('已选择的 DXVK 必须能替换要求的 64 位文件', async t => {
  const { root, proton, wine, image } = await workspace(t)
  const selection = { path: join(root, 'installed') }
  const dxvk = join(wine, 'dxvk/x86_64-windows')
  for (const dll of ['dxgi.dll', 'd3d11.dll']) await fixtureFile(join(dxvk, dll), image)
  await fixtureFile(join(selection.path, 'x64/dxgi.dll'), image)
  // 只有 32 位版本时不能以 Proton 自带的 64 位副本代替所选版本。
  await fixtureFile(join(selection.path, 'x86/d3d11.dll'), image)
  const check = () => verifyGraphicsLayer(proton, 'dxvk', selection)
  await assert.rejects(check(), /缺少可替换的 64 位 DLL/)
  await fixtureFile(join(selection.path, 'x64/d3d11.dll'), image)
  assert.equal(await check(), selection.path)
  // 同一个组件多个候选时不按遍历顺序猜测应当使用哪一份。
  await fixtureFile(join(selection.path, 'amd64/d3d11.dll'), image)
  await assert.rejects(check(), /多个同架构/)
})

test('挂载前已确定游戏 DLL 和启动参数，拒绝链接后回收独占目录', async t => {
  const { root, profile, snapshot, target } = await dx12Workspace(t)
  const { mods, shaders } = migotoPaths(root, snapshot.taskId, 'dx12')
  // 只使用本轮独占文件，不依赖本机挂载权限或真正启动游戏。
  const marker = await fixtureFile(join(shaders, 'shader.txt'), 'user file')
  await fixtureFile(join(mods, 'nested', 'file.txt'))
  await fixtureIo(symlink, marker, join(mods, 'nested', 'invalid-link'))
  profile.launch.env = [{ key: 'WINEDLLOVERRIDES', value: 'd3d12=b;wininet=b' }]
  const plan = await planGame(root, { config: readLaunchRequest(profile), target, migoto: snapshot })
  assert.equal(plan.gameEnv.WINEDLLOVERRIDES, 'wininet=b;d3d12,d3d12core,dxgi=n')
  // 前置脚本和注册表保持原始环境，兼容层路径由执行器绑定。
  assert.equal(plan.env.WINEDLLOVERRIDES, 'd3d12=b;wininet=b')
  assert.equal(plan.gameEnv.PROTONPATH, undefined)
  await assert.rejects(runDx12Scope(undefined, { plan }), /不能包含链接/)
  await assertMissing(plan.bridge.root)
  assert.equal(await fixtureIo(readFile, marker, 'utf8'), 'user file')
})

test('注册表导入和应用版本按宿主计划执行，失败时不继续启动', async t => {
  const { root, proton: tool } = await workspace(t)
  await fixtureFile(join(tool, 'toolmanifest.vdf'), 'local tool')
  const prefix = await mkdtemp(join(root, 'prefix-'))
  const executable = await fixtureFile(join(root, 'test app.exe'))
  const registryFile = await fixtureFile(join(root, 'test settings.reg'))
  const output = join(root, 'commands')
  // 只观察测试脚本实际收到的参数；不读取开发机注册表或加载任何运行库。
  await fixtureFile(join(tool, 'proton'), '#!/bin/sh\nprintf "%s\\n" "$@" >> "$OUTPUT"\n[ "$3" != add ]\n', 0o700)
  const config = readLaunchRequest({
    runtime: { proton: { version: 'custom', directory: tool, registryFile, windows: '11', pressureVessel: false } },
    launch: { executable, prefix, env: [{ key: 'OUTPUT', value: output }] },
  })
  const plan = await planGame(root, { config })
  const report = {}
  await assert.rejects(runPayload(plan, {}, report), /无法设置游戏的 Windows 版本/)
  assert.equal(report.stage, 'registry')
  const actual = await fixtureIo(readFile, output, 'utf8')
  // 两条命令都复用与游戏相同的 Proton，但不含游戏包装参数。
  assert.deepEqual(actual.trim().split('\n'), plan.proton.registryCommands.flatMap(command => ['waitforexitandrun', ...command]))
  assert.match(actual, /AppDefaults\\test app\.exe/)
  assert.match(actual, /win11/)
})
