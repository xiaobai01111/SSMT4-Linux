import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdir, readFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { planGame } from '../fixtures/runtime.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { addonName, originalId, stageSession } from './game-migoto-dx12-worker.mjs'
import { fixtureFile, fixtureIo, fixtureWorkspace, windowsPath } from './game-runtime-files.mjs'

export const hash = data => createHash('sha256').update(data).digest('hex')
// 与上游一样使用带 BOM 和 CRLF 的模板，以便发现解码或重写行尾的错误。
const seed = Buffer.from('\uFEFF[wwmi-dx12]\r\nwwmi_dir =\r\ndebug = 0\r\n', 'utf16le')
const fullMessage = "Failed to load add-on from '%s' with error code %lu!"
export const reshadeBytes = Buffer.from('session runtime fixture')
export const reshadeRuntimeSha256 = hash(reshadeBytes)
export const overrides = 'DXGI.DLL,wininet=b; *dxgi=n,b;d3d12=b;d3dcompiler_47=b'
export const engineContent = '[SystemSettings]\nr.Streaming.Boost=2\n'
export const enginePath = data => join(data.target.gameDir, 'Client/Saved/Config/WindowsNoEditor/Engine.ini')

// 离线暂存与 Linux 挂载从同一份启动资料生成计划，不在夹具中拼装会话输入。
export const preview = ({ root, target, snapshot, profile }) => planGame(root, { config: readLaunchRequest(profile), target, migoto: snapshot })

// 直接走实际的暂存入口，不让测试自己组装一个看似正确的会话目录。
export async function stageFixture(t, plan) {
  const { root, runtime } = await stageSession(t, plan)
  return { base: join(root, 'reshade'), body: join(runtime, 'Binaries/Win64'), root }
}

export async function assertFile(path, expected, encoding = 'utf8') {
  const actual = await fixtureIo(readFile, path, encoding)
  if (expected instanceof RegExp) assert.match(actual, expected, path)
  else assert.equal(actual, expected, path)
}

export async function host(data, { full = true, version = '6.8.0.2026', exe = data.exe } = {}) {
  // 只有文件头和能力诊断文本，没有可执行节；这些字节只能供只读元数据测试。
  const bytes = Buffer.alloc(256)
  bytes.writeUInt16LE(0x5a4d); bytes.writeUInt32LE(64, 60); bytes.writeUInt32LE(0x4550, 64)
  bytes.writeUInt16LE(0x8664, 68); bytes.writeUInt16LE(0x20b, 88)
  bytes.set(Buffer.from(full ? fullMessage : 'because this build of ReShade has only limited add-on functionality.'), 100)
  const dll = join(data.body, 'dxgi.dll')
  await fixtureFile(dll, bytes)
  await fixtureFile(join(data.body, 'ReShade.log'), `Initializing crosire's ReShade version '${version}' (64-bit) loaded from '${windowsPath(dll)}' into '${windowsPath(exe)}' (0x1) ...\nSearching for add-ons (*.addon, *.addon64) in '${windowsPath(data.body)}' ...`)
}

export async function fixture(t, { addon = 'documented plugin fixture, not executable', managed = false } = {}) {
  const root = await fixtureWorkspace(t, 'ssmt4-wwmi-original-')
  // 外部正文、私有前缀和任务工作区互相独立，不使用玩家的游戏或账号。
  const target = { gameDir: join(root, 'external'), entry: 'Client/Binaries/Win64/嵌套 Registered Game.exe', prefix: join(root, 'prefix'), imported: true }
  const exe = join(target.gameDir, target.entry), body = dirname(exe), task = join(root, 'Game', '5')
  const core = join(root, 'WWMI package'), tool = join(root, 'proton'), bridge = join(root, 'Bridge.exe')
  const pkg = join(root, 'managed')
  // 摘要由夹具自行计算；名称、内容和模板均属于原版运行树的指纹。
  const members = { [addonName]: addon, 'wwmi_dx12/IbVbHash.cso': 'shader data', 'wwmi_dx12.ini.seed': seed }
  const digest = hash(Object.keys(members).sort().map(name => `${name}\0${hash(members[name])}\n`).join(''))
  for (const [name, content] of Object.entries(members)) await fixtureFile(join(pkg, name), content)
  // 禁用包与启用包同属于真实任务，只有后者应当出现在视图中。
  const files = [exe, bridge, join(tool, 'proton'), join(tool, 'toolmanifest.vdf'), join(core, 'd3dx.ini'), join(core, 'Core/WWMI/package.ini'), join(target.prefix, 'fixture'), join(task, 'Mod/DX12/Mods/visible.ini'),
    join(task, 'Mod/DX12/Mods/.Mods/Outfit.disable/disabled.ini'), join(task, 'Mod/DX11/Mods/dx11.ini')]
  for (const path of files) await fixtureFile(path, path === bridge ? 'SSMT4_BRIDGE_CONFIG_TOML_V4' : 'fixture', 0o700)
  // 实际启动在持有安装任务租约时已经准备工作区，离线测试只模拟此前置条件。
  await fixtureIo(mkdir, join(task, 'Mod/DX12/ShaderFixes'), { recursive: true })
  const snapshot = { importer: 'wwmi', dataDir: root, taskId: '5', wwmiDx12Files: pkg, wwmiCoreDirectory: core,
    wwmiSession: { argument: '-dx12', clientRoot: 'Client' },
    wwmiDx12: { package: originalId, version: 'v2026.11.2', size: 22_909_969, sha256: 'a'.repeat(64), runtimeSha256: digest },
    options: { executable: bridge, arguments: '-dx11' } }
  const profile = { launch: { migotoEnabled: true, migotoMode: originalId, args: '"two words" -dx11' }, runtime: { proton: { version: 'custom', directory: tool, pressureVessel: false } } }
  const data = { root, body, exe, target, snapshot, task, pkg, core, tool, profile }
  if (managed) {
    // 使用不同于当前发行的版本和长度；运行端只消费 Rust 已核准的快照。
    snapshot.wwmiDx12.reshade = { version: '6.9.1', size: 1234, sha256: 'b'.repeat(64), runtimeSha256: reshadeRuntimeSha256 }
    snapshot.reshadeLibrary = await fixtureFile(join(root, 'reshade-addon', 'ReShade64.dll'), reshadeBytes)
    profile.launch.env = [{ key: 'WINEDLLOVERRIDES', value: overrides }]
  } else await host(data)
  return data
}
