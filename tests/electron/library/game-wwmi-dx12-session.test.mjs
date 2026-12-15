import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { join } from 'node:path'
import test from 'node:test'
import { addonName, originalId, runDx12Scope } from './game-migoto-dx12-worker.mjs'
import { assertMissing, fixtureFile, windowsPath } from './game-runtime-files.mjs'
import { assertFile, engineContent, enginePath, fixture, overrides, preview, reshadeRuntimeSha256 } from './game-wwmi-dx12-fixture.mjs'

// 这组用例会实际挂载 Linux 文件视图，仅由显式启用的桌面用户运行。
const skip = !process.env.SSMT4_WWMI_SESSION_TEST

for (const preexisting of [false, true]) test(`真实托管会话的 ReShade 和 Engine.ini 写入只留在私有视图（已有设置：${preexisting}）`, { skip }, async t => {
  const data = await fixture(t, { managed: true })
  // 分别验证保全已有配置和不凭空创建配置，原日志在两种情况下都保留。
  const engine = enginePath(data), existingLog = join(data.body, 'ReShade.log')
  if (preexisting) await fixtureFile(engine, engineContent)
  await fixtureFile(existingLog, 'keep this user log')
  const plan = await preview(data)
  const session = join(data.root, randomUUID().replaceAll('-', '')), receipt = join(data.root, 'observed')
  await fixtureFile(join(session, 'reserved'))
  // Proton 替身核对实际运行视图，注册表帮助进程则走自己的 DLL 配置。
  await fixtureFile(join(data.tool, 'proton'), `#!/usr/bin/bash
set -eu
shift
if [[ "$1" == *reg.exe ]]; then
    [[ "$WINEDLLOVERRIDES" == "$USER_OVERRIDES" ]]
    exit
fi
[[ "$1" == */ssmt4-bridge.exe && "$2" == --config && "$WINEDLLOVERRIDES" == 'wininet=b;d3d12=b;d3dcompiler_47=b;dxgi=n' ]]
[[ $(sha256sum dxgi.dll) == "$DLL_SUM" && -s wwmi_dx12.ini && -s wwmi_dx12/IbVbHash.cso && ! -e d3d12.dll ]]
base=$(sed -n 's/^BasePath=Z://p' ReShade.ini | tr '\\\\' '/')
[[ -n "$base" && -s "$base/wwmi_dx12.addon64" && -s "$base/ReShade.ini" ]]
[[ $(<"$ENGINE_INI") == "$ENGINE_ORIGINAL" ]]
printf session > "$ENGINE_INI"
[[ $(<"$base/Engine.ini") == session ]]
printf session > wwmi_dx12_addon.log
[[ $(<"$base/wwmi_dx12_addon.log") == session ]]
printf temporary > "$base/ReShade.log"
[[ ! -e "$HIDDEN_MOD" ]]
printf cache > wwmi_dx12/cache/observed
printf ordinary-write > unrelated
printf ok > "$RECEIPT"
`, 0o700)
  Object.assign(plan.env, { RECEIPT: receipt, USER_OVERRIDES: overrides, DLL_SUM: `${reshadeRuntimeSha256}  dxgi.dll`,
    HIDDEN_MOD: join(data.task, 'Mod/DX12/Mods/.Mods/Outfit.disable/disabled.ini'), ENGINE_INI: engine, ENGINE_ORIGINAL: preexisting ? engineContent.trimEnd() : '',
    RESHADE_BASE_PATH_OVERRIDE: windowsPath(data.body) })
  assert.deepEqual(await runDx12Scope(session, { plan, target: data.target }), { cleanup: true, failed: false })
  // 私有挂载回收后，游戏自身的普通写入仍可见，不能把整个本体变成只读层。
  await assertFile(receipt, 'ok')
  if (preexisting) await assertFile(engine, engineContent)
  else await assertMissing(engine)
  await assertFile(existingLog, 'keep this user log')
  await assertFile(join(data.body, 'unrelated'), 'ordinary-write')
  await assertFile(join(data.task, 'Mod/DX12/.cache', originalId, 'observed'), 'cache')
  for (const name of ['dxgi.dll', 'ReShade.ini', addonName, 'wwmi_dx12_addon.log']) await assertMissing(join(data.body, name))
  await assertMissing(plan.bridge.root)
})

// 显式的 Linux 集成用例只读测试夹具：在真实命名空间运行普通验证命令，不执行插件或游戏。
for (const custom of [false, true]) test(`真实隔离视图仅提供原版插件和缓存，并在组退出后回收（${custom}）`, { skip }, async t => {
  const data = await fixture(t)
  // 手动 ReShade 也需要防止同一插件直接改写旧配置。
  await fixtureFile(enginePath(data), engineContent)
  const external = join(data.root, 'external addons')
  if (custom) {
    await fixtureFile(join(external, 'other.addon'), 'existing')
    await fixtureFile(join(data.body, 'ReShade.ini'), `[ADDON]\nAddonPath=${windowsPath(external)}\n`)
  }
  const plan = await preview(data)
  const session = join(data.root, randomUUID().replaceAll('-', '')), receipt = join(data.root, 'observed')
  // 实际 scope 需要独占目录，其现有文件不应影响本次结果。
  await fixtureFile(join(session, 'reserved'))
  // 兼容层夹具在现有游戏组内检查实际可见文件；不是渲染成功的替身回执。
  const inspect = `#!/usr/bin/bash
set -eu
shift
[[ "$1" == *reg.exe ]] && exit 0
[[ "$1" == */ssmt4-bridge.exe && "$2" == --config && -f ./wwmi_dx12.ini && -f ./wwmi_dx12/IbVbHash.cso ]]
[[ ! -e d3d12.dll && ! -e d3dx.ini && -f "$PUBLIC_VIEW/wwmi_dx12.addon64" ]]
[[ "$CHECK_EXISTING" == 0 || -f "$PUBLIC_VIEW/other.addon" ]]
printf persistent > ./wwmi_dx12/cache/observed
printf temporary > "$ENGINE_INI"
printf ok > "$CHECK_RECEIPT"
`
  await fixtureFile(join(data.tool, 'proton'), inspect, 0o700)
  plan.env.CHECK_RECEIPT = receipt
  plan.env.ENGINE_INI = enginePath(data)
  plan.env.CHECK_EXISTING = custom ? '1' : '0'
  plan.env.PUBLIC_VIEW = custom ? join(plan.bridge.root, 'addon-view') : data.body
  const result = await runDx12Scope(session, { plan, target: data.target })
  assert.deepEqual(result, { cleanup: true, failed: false })
  await assertFile(receipt, 'ok')
  await assertFile(enginePath(data), engineContent)
  // 挂载已拆除，但只有插件自己的缓存应留在任务下。
  await assertFile(join(data.task, 'Mod/DX12/.cache', originalId, 'observed'), 'persistent')
  await assertMissing(join(data.body, addonName)); await assertMissing(join(data.body, 'wwmi_dx12')); await assertMissing(plan.bridge.root)
  if (custom) await assertFile(join(data.body, 'ReShade.ini'), `[ADDON]\nAddonPath=${windowsPath(external)}\n`)
})

test('Linux 拒绝空的最终插件视图，不把游戏交给 Proton', { skip }, async t => {
  // 特意登记空内容的测试指纹：暂存摘要能通过，必须由最终挂载视图阻止启动。
  const data = await fixture(t, { addon: '' }), plan = await preview(data)
  const session = join(data.root, randomUUID().replaceAll('-', ''))
  const started = join(data.root, 'should-not-start')
  await fixtureFile(join(session, 'reserved'))
  await fixtureFile(join(data.tool, 'proton'), `#!/bin/sh\nprintf started > "$STARTED"\n`, 0o700)
  plan.env.STARTED = started
  await assert.rejects(runDx12Scope(session, { plan, target: data.target }), /DX12 会话中缺少已准备的配置或运行库/)
  await assertMissing(started)
  await assertMissing(join(data.body, addonName))
  await assertMissing(plan.bridge.root)
})

test('受管 Engine.ini 绑定挂载失败不执行游戏命令', { skip }, async t => {
  const data = await fixture(t, { managed: true }), path = enginePath(data)
  await fixtureFile(path, engineContent)
  const plan = await preview(data), session = join(data.root, randomUUID().replaceAll('-', ''))
  await fixtureFile(join(session, 'reserved'))
  const started = join(data.root, 'started'), bin = join(data.root, 'bin')
  await fixtureFile(join(data.tool, 'proton'), `#!/bin/sh\nprintf started > "$STARTED"\n`, 0o700)
  plan.env.STARTED = started
  // 仅替换这一次绑定的来源；其余挂载仍由真实的 mount 和 mergerfs 完成。
  await fixtureFile(join(bin, 'mount'), '#!/bin/sh\ncase "$4" in */Engine.ini) exec /usr/bin/mount --bind "$3.missing" "$4";; esac\nexec /usr/bin/mount "$@"\n', 0o700)
  // 只让本例的工具解析命中失败夹具，其他后端仍使用宿主 mount。
  const original = process.env.PATH
  t.after(() => { process.env.PATH = original })
  process.env.PATH = `${bin}:${original}`
  await assert.rejects(runDx12Scope(session, { plan, target: data.target }), /绑定挂载失败/)
  // 挂载失败既不能进入游戏进程，也要回收已准备的工作区。
  await assertMissing(started); await assertMissing(plan.bridge.root)
  await assertFile(path, engineContent)
})
