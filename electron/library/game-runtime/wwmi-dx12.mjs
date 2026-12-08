import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, open, readFile, readdir, realpath, rename, symlink, writeFile } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path'
import { LaunchError } from './environment.mjs'
import { entryAt, folder, migotoPaths } from './migoto-layout.mjs'
import { windowsPath } from './migoto.mjs'
import { reshadeHost, sessionAddonConfig } from './reshade-addon.mjs'

export const originalId = 'wwmi-dx12'
export const addonName = 'wwmi_dx12.addon64'
const dataFolder = 'wwmi_dx12', seedName = 'wwmi_dx12.ini.seed'
const invalidPackage = 'WWMI-DX12 原版插件包不完整或与登记的 SHA-256 不符。'
const missingCore = '请部署包含 d3dx.ini 和 Core/WWMI 的 WWMI 核心。'
const hex = /^[0-9a-f]{64}$/
// 大小上限与 Rust 解包预算一致；清单里的 size 指安装器，不是 DLL。
const runtimeLimit = 256 * 1024 * 1024
const invalidReshade = '托管 ReShade 运行库大小无效或与登记的 SHA-256 不匹配。'
const reshadeSlots = new Set(['dxgi.dll', 'reshade.ini', 'wwmi_dx12_addon.log'])
const engineConfig = ['Saved', 'Config', 'WindowsNoEditor', 'Engine.ini']

// RT 的登记和 ProjectBunny 的库收据都不能授权这条插件入口。
export function originalBackend(snapshot) {
  const pin = snapshot?.wwmiDx12
  if (snapshot?.importer !== 'wwmi' || pin?.package !== originalId || !hex.test(pin.sha256) || !hex.test(pin.runtimeSha256)) {
    throw new LaunchError('此游戏未登记原版 WWMI-DX12 资源包。')
  }
  return pin
}

// 路径由 Rust 使用活动清单核对安装收据后给出，不接受用户另选一个插件。
export function originalPackage(snapshot) {
  const { runtimeSha256 } = originalBackend(snapshot)
  if (!snapshot.wwmiDx12Files || !isAbsolute(snapshot.wwmiDx12Files)) {
    throw new LaunchError('请在 3DMigoto 管理中下载并部署原版 WWMI-DX12。')
  }
  return { root: snapshot.wwmiDx12Files, runtimeSha256 }
}

export function managedReshade(snapshot) {
  const pin = snapshot.wwmiDx12.reshade
  if (pin === undefined) return
  if (!/^\d+\.\d+\.\d+$/.test(pin?.version) || !Number.isSafeInteger(pin.size) || pin.size <= 0 ||
      !hex.test(pin.sha256) || !hex.test(pin.runtimeSha256)) {
    throw new LaunchError('已登记的 ReShade 完整插件版版本或摘要无效。')
  }
  const path = snapshot.reshadeLibrary
  if (typeof path !== 'string' || !isAbsolute(path) || path.includes('\0')) {
    throw new LaunchError(`请在 3DMigoto 管理中下载并部署已登记的 ReShade ${pin.version} 完整插件版。`)
  }
  return { path, version: pin.version, runtimeSha256: pin.runtimeSha256 }
}

export function managedWwmiClient(body) {
  return resolve(body, '../..')
}

export async function verifyManagedReshade({ path, runtimeSha256 }, destination) {
  try {
    const file = await member({ path, destination, remaining: runtimeLimit, invalid: invalidReshade })
    if (!file.size || file.digest !== runtimeSha256) throw new LaunchError(`${invalidReshade} ${path}`)
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(`无法读取或暂存托管 ReShade：${cause.message}`, { cause })
  }
}

export async function verifyOriginalReshade(managed, { executable, prefix, gameDir }, baseOverride) {
  if (!managed) return (await reshadeHost(executable, prefix, baseOverride)).version
  const body = dirname(executable)
  // 固定插件从本体目录向上两层查找 Saved，合并视图只能留在登记的游戏根内。
  const client = managedWwmiClient(body)
  const scope = relative(await realpath(gameDir), client)
  if (scope === '..' || scope.startsWith('../') || client === '/' || client === '/tmp') {
    throw new LaunchError('托管 ReShade 无法在已登记的游戏目录内隔离 Engine.ini。')
  }
  const conflict = (await readdir(body)).find(name => reshadeSlots.has(name.toLowerCase()))
  if (conflict) throw new LaunchError(`游戏本体旁存在 ${conflict}，托管 ReShade 会话不会覆盖该文件或目录。`)
  await prepareEngineIni(body)
  await verifyManagedReshade(managed)
  return managed.version
}

async function dataMembers(root, prefix, members) {
  // 根目录只取公开插件、配置模板及私有数据树；包内启动脚本从不进入会话。
  for (const entry of await readdir(join(root, prefix), { withFileTypes: true })) {
    const path = `${prefix}${entry.name}`
    if (!/^[\w.+-]+$/.test(entry.name) || members.length >= 4096 || path.split('/').length > 16) throw new LaunchError(invalidPackage)
    if (entry.isDirectory()) await dataMembers(root, `${path}/`, members)
    else if (entry.isFile()) members.push(path)
    else throw new LaunchError(invalidPackage)
  }
}

async function member({ path, destination, remaining, invalid = invalidPackage }) {
  // 检查父目录及最后一段，防止解包后被换成链接或会阻塞读取的设备。
  if (await realpath(path) !== path) throw new LaunchError(`运行时文件路径含链接：${path}`)
  await using source = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  const info = await source.stat()
  // 文件大小和类型来自同一描述符，不再按名称重新打开这份证据。
  if (!info.isFile() || info.size > remaining) throw new LaunchError(invalid)
  if (destination) await folder(dirname(destination), true)
  await using output = destination ? await open(destination, 'wx', 0o600) : null
  return await hashMember({ source, output }, info.size, invalid)
}

async function eachBlock(source, size, consume) {
  // 直接读取已打开的句柄，不依赖异步流和 await using 的关闭顺序。
  const buffer = Buffer.allocUnsafe(Math.min(64 * 1024, size + 1))
  for (;;) {
    const { bytesRead } = await source.read(buffer, 0, buffer.length)
    if (!bytesRead) return
    // 写入完成后才复用缓冲区，避免把下一块覆盖到尚未消费的视图。
    await consume(buffer.subarray(0, bytesRead))
  }
}

async function hashMember({ source, output }, expectedSize, invalid) {
  const digest = createHash('sha256')
  let size = 0
  // 摘要和暂存采用同一组字节；不把一次成功的清单检查当成之后复制的证明。
  await eachBlock(source, expectedSize, async block => {
    size += block.length
    if (size > expectedSize) throw new LaunchError(invalid)
    digest.update(block)
    if (output) await output.writeFile(block).catch(cause => { throw new LaunchError('无法写入已校验的 WWMI-DX12 会话文件。', { cause }) })
  })
  if (size !== expectedSize) throw new LaunchError(invalid)
  return { digest: digest.digest('hex'), size }
}

export async function verifyOriginalPackage({ root, runtimeSha256 }, destination) {
  try {
    if (await realpath(root) !== root || !(await lstat(join(root, dataFolder))).isDirectory()) throw new LaunchError(invalidPackage)
    const names = [addonName, seedName]
    await dataMembers(root, `${dataFolder}/`, names)
    const tree = createHash('sha256')
    let remaining = runtimeLimit
    // 摘要按相对路径的字节顺序计算；文件名也是签入内容，改名不能命中同一收据。
    for (const name of names.sort()) {
      const file = await member({ path: join(root, name), destination: destination && join(destination, name), remaining })
      tree.update(`${name}\0${file.digest}\n`)
      remaining -= file.size
    }
    const actual = tree.digest('hex')
    if (actual !== runtimeSha256) throw new LaunchError(invalidPackage)
    return actual
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(invalidPackage, { cause })
  }
}

function taskResources(paths) {
  // 活跃和禁用包由现有管理器移动；不能另建一棵空目录把仍待迁移的 Mods 遮住。
  if (entryAt(join(paths.game, 'Mods'))) throw new LaunchError('请先在 Mod 管理中迁移或整理旧 Mods 目录。')
  for (const dir of [paths.mods, paths.shaders]) {
    const entry = entryAt(dir)
    if (entry && !entry.isDirectory()) throw new LaunchError('WWMI 的 Mod 或 ShaderFixes 路径不是普通目录。')
  }
}

export async function originalCore(snapshot) {
  const paths = migotoPaths(snapshot.dataDir, snapshot.taskId)
  try {
    const root = snapshot.wwmiCoreDirectory
    if (!root || !isAbsolute(root) || await realpath(root) !== root) throw new LaunchError(missingCore)
    const core = join(root, 'Core')
    // 不需要 DX11 的运行库，但配置和核心必须来自同一套 WWMI。
    if (await realpath(core) !== core || !entryAt(join(root, 'd3dx.ini'))?.isFile() || !entryAt(join(core, 'WWMI'))?.isDirectory()) throw new LaunchError(missingCore)
    if (await realpath(paths.game) !== paths.game) throw new LaunchError('WWMI 的任务资源目录不可用。')
    taskResources(paths)
    return { root, mods: paths.mods, shaders: paths.shaders }
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(missingCore, { cause })
  }
}

async function stageOriginalCore(core, workspace) {
  await folder(workspace, true)
  // 插件读上游命名的 Mods；真实文件仍归任务所有，.Mod 不得进入这个视图。
  await Promise.all([folder(core.mods, true), folder(core.shaders, true)])
  for (const [name, target] of [['d3dx.ini', join(core.root, 'd3dx.ini')], ['Core', join(core.root, 'Core')], ['Mods', core.mods], ['ShaderFixes', core.shaders]]) {
    await symlink(target, join(workspace, name))
  }
}

async function taskCache(game) {
  let directory = game
  // 只在已验证任务下创建原版自己的缓存，不接受用户目录或链接作为写入目的地。
  for (const name of ['ModDX12', originalId, 'cache']) {
    directory = join(directory, name)
    await folder(directory, true)
    if (await realpath(directory) !== directory) throw new LaunchError('WWMI-DX12 的任务缓存路径冲突。')
  }
  return directory
}

async function addonDestination(host, dx12, stage) {
  if (host.directory === dx12.body) return stage.runtime
  // 自定义插件目录只读合并。不能让它作为父目录把游戏或临时会话挂进自己。
  if (host.directory === '/' || [dx12.body, stage.root].some(path => path.startsWith(`${host.directory}/`))) throw new LaunchError('ReShade 插件目录不能是游戏或会话的上级目录。')
  const existing = await readdir(host.directory)
  if (existing.some(name => name.toLowerCase() === addonName)) throw new LaunchError('ReShade 插件目录中已有 WWMI-DX12，本次不会覆盖。')
  await Promise.all(['addon-added', 'addon-base', 'addon-view'].map(name => folder(join(stage.root, name), true)))
  const iniPath = await sessionAddonConfig(host, stage.root, windowsPath(join(stage.root, 'addon-view')))
  stage.addon = { directory: host.directory, iniPath }
  return join(stage.root, 'addon-added')
}

async function engineComponent(parent, part) {
  const entries = await readdir(parent, { withFileTypes: true }).catch(error => { if (error.code === 'ENOENT') return []; throw error })
  const matches = entries.filter(entry => entry.name.toLowerCase() === part.toLowerCase())
  if (matches.length > 1) throw new LaunchError(`游戏配置路径有大小写冲突：${join(parent, part)}`)
  const name = matches[0]?.name ?? part
  const path = join(parent, name)
  // 保留原目录大小写，但不能沿链接把私有视图映射到登记根目录之外。
  if (matches[0] && (matches[0].isSymbolicLink() || await realpath(path) !== path)) throw new LaunchError(`游戏配置路径含链接：${path}`)
  return path
}

async function prepareEngineIni(body, stage) {
  const client = managedWwmiClient(body)
  let path = client
  try {
    for (const part of engineConfig) path = await engineComponent(path, part)
    await using input = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
      .catch(error => { if (error.code !== 'ENOENT') throw error })
    // 缺失与普通文件是两条合法分支；设备和目录不能被交给插件读写。
    const info = await input?.stat()
    if (info && !info.isFile()) throw new LaunchError(`游戏 Engine.ini 不是普通文件：${path}`)
    // 依赖检测只打开原件；实际暂存重新检查，并从同一描述符复制。
    if (!stage) return
    const name = relative(client, path), slot = join(stage.runtime, name)
    // 先预留挂载位，再填充独立副本；原件不存在时插件也只会看到私有空文件。
    await folder(dirname(slot), true)
    await writeFile(slot, '', { flag: 'wx' })
    await using output = await open(join(stage.root, 'reshade', 'Engine.ini'), 'wx', 0o600)
    if (input) await eachBlock(input, info.size, block => output.writeFile(block))
    stage.engineIni = name
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(`无法隔离游戏 Engine.ini：${cause.message}`, { cause })
  }
}

async function stageManagedReshade({ body, original: { reshade } }, stage, runtime) {
  const base = join(stage.root, 'reshade')
  await verifyManagedReshade(reshade, join(runtime, 'dxgi.dll'))
  await folder(join(base, 'cache'), true)
  const files = [
    // 本体旁的 BasePath 与游戏命令的环境变量均指向同一私有目录。
    [join(runtime, 'ReShade.ini'), `[INSTALL]\nBasePath=${windowsPath(base)}\n`],
    [join(base, 'ReShade.ini'), '[INSTALL]\nLogging=1\n[GENERAL]\nIntermediateCachePath=cache\n[SCREENSHOT]\nSavePath=.\n'],
    [join(runtime, 'wwmi_dx12_addon.log'), ''],
    [join(base, 'wwmi_dx12_addon.log'), ''],
  ]
  await Promise.all(files.map(([path, content]) => writeFile(path, content, { flag: 'wx', mode: 0o600 })))
  await prepareEngineIni(body, stage)
  // 只允许托管插件进入私有 ReShade 搜索目录；着色器和配置仍由本体视图提供。
  return base
}

export async function stageOriginal(dx12, stage, files) {
  const { pkg, core, reshade } = dx12.original
  const body = dx12.body
  const runtime = reshade ? join(stage.runtime, relative(managedWwmiClient(body), body)) : stage.runtime
  const addons = reshade ? await stageManagedReshade(dx12, stage, runtime) :
    await addonDestination(await reshadeHost(files.executable, files.prefix, dx12.original.baseOverride), dx12, stage)
  const source = join(stage.root, 'release'), workspace = join(stage.root, 'WWMI')
  // 独占会话只发布固定包内的运行文件，不执行安装器或 BAT/PowerShell。
  // 游戏和目录仍受已有会话租约保护，但下载后的文件在交付前还要逐个复核。
  await verifyOriginalPackage(pkg, source)
  await stageOriginalCore(core, workspace)
  // 上游运行数据只读，唯一写回的是本任务的着色器缓存。
  await rename(join(source, dataFolder), join(runtime, dataFolder)).catch(cause => { throw new LaunchError('无法发布 WWMI-DX12 会话数据。', { cause }) })
  stage.cache = await taskCache(dirname(core.mods))
  await Promise.all([folder(join(stage.root, 'plugin-cache'), true), folder(join(runtime, dataFolder, 'cache'), true)])
  const seed = (await readFile(join(source, seedName))).toString('utf16le')
  if (!seed.startsWith('\uFEFF') || !/^wwmi_dir\s*=[ \t]*\r?$/m.test(seed)) throw new LaunchError(invalidPackage)
  const ini = seed.replace(/^wwmi_dir[ \t]*=[ \t]*/m, () => `wwmi_dir = ${windowsPath(workspace)}`)
  // 保留官方模板的 UTF-16LE BOM 和行尾；只填写本会话的 WWMI 路径。
  const config = join(runtime, 'wwmi_dx12.ini')
  await writeFile(config, Buffer.from(ini, 'utf16le'), { flag: 'wx', mode: 0o600 }).catch(cause => { throw new LaunchError(`无法生成 WWMI-DX12 会话配置：${config}`, { cause }) })
  return rename(join(source, addonName), join(addons, addonName))
}
