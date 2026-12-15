import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { fileURLToPath } from 'node:url'
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

export async function fixtureFile(path, content = '', mode = 0o600) {
  try {
    await mkdir(dirname(path), { recursive: true })
    await writeFile(path, content, { mode })
  } catch (cause) {
    // 区分夹具准备失败与实际的运行环境回归。
    throw new Error(`无法创建运行环境测试夹具：${path}`, { cause })
  }
  return path
}

export async function fixtureIo(operation, path, ...args) {
  try {
    return await operation(path, ...args)
  } catch (cause) {
    // 链接和重命名失败同时报告源路径和目标路径。
    const location = cause?.dest ? `${path} → ${cause.dest}` : path
    throw new Error(`运行环境测试文件操作 ${operation.name} 失败：${location}`, { cause })
  }
}

export async function fixtureWorkspace(t, prefix) {
  const root = await fixtureIo(mkdtemp, join(tmpdir(), prefix))
  // 创建后立即登记清理，后续准备夹具失败也不会留下目录。
  t.after(() => fixtureIo(rm, root, { recursive: true, force: true }))
  return root
}

export async function readFixtureJson(path) {
  const content = await fixtureIo(readFile, path, 'utf8')
  try {
    return JSON.parse(content)
  } catch (cause) {
    throw new Error(`无法解析运行环境测试 JSON：${path}`, { cause })
  }
}

export function assertMissing(path, probe = access) {
  // 默认不打开文件；指定操作时保留其原始错误码供断言检查。
  const accessible = probe(path)
  return assert.rejects(accessible, { code: 'ENOENT' }, path)
}

export function readinessReport(migoto, launch = { migotoMode: 'dx12' }, target) {
  const worker = fileURLToPath(new URL('../fixtures/worker.mjs', import.meta.url))
  const input = JSON.stringify({ profile: { launch }, migoto, target })
  // 清空工具搜索路径隔离主机差异；依赖检测本身不启动游戏、Bridge 或脚本。
  const result = spawnSync(process.execPath, [worker, 'migoto-check'], { input, encoding: 'utf8', env: { ...process.env, PATH: '' } })
  assert.equal(result.status, 0, result.stderr)
  return JSON.parse(result.stdout)
}

export async function dx12Workspace(t) {
  // 不读取真实游戏或用户配置；每个场景自行拥有目录和兼容层替身。
  const root = await fixtureWorkspace(t, 'ssmt4-dx12-unit-')
  const target = { gameDir: join(root, 'body'), entry: 'Nested/Game name.exe', prefix: join(root, 'prefix'), imported: true }
  const app = join(target.gameDir, target.entry)
  const tool = join(root, 'proton')
  // 游戏入口也供原生模式测试，因而与模拟 Proton 同样设置执行权限。
  const files = [app, join(tool, 'proton'), join(tool, 'toolmanifest.vdf'), join(target.prefix, 'fixture')]
  await Promise.all(files.map(path => fixtureFile(path, 'test file', 0o700)))
  const executable = join(root, 'Custom Bridge.exe'), dx12Library = join(root, 'd3d12.dll')
  await Promise.all([fixtureFile(executable, 'SSMT4_BRIDGE_CONFIG_TOML_V4'), fixtureFile(dx12Library, 'pinned fixture')])
  const snapshot = { dataDir: root, taskId: '42', importer: 'zzmi', dx12Library,
    dx11: { argument: '-use-d3d11' },
    dx12: { importer: 'projectbunny', argument: '-verified-d3d12', sha256: createHash('sha256').update('pinned fixture').digest('hex'), version: 'v1.3.28' },
    options: { executable, arguments: '"" -DX11 -force-vulkan -force-d3d12 --vulkan -VERIFIED-D3D12=1', method: 'shell', injection: 'hook' } }
  const profile = { runtime: { proton: { version: 'custom', directory: tool, pressureVessel: false }, vkd3d: { forceDx12: true } },
    launch: { migotoEnabled: true, migotoMode: 'dx12', args: '-dx12 "space arg" -use-d3d11 -keep=on' } }
  return { root, target, app, snapshot, profile }
}

// 独立计算夹具期望值，不能用被测的宿主路径转换生成断言。
export const windowsPath = path => 'Z:' + path.replaceAll('/', '\\')
