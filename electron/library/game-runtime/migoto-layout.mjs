import { constants, lstatSync } from 'node:fs'
import { copyFile, cp, mkdir, mkdtemp, readFile, readdir, readlink, realpath, rename, rm, symlink, writeFile } from 'node:fs/promises'
import { createPublicKey, verify } from 'node:crypto'
import { basename, dirname, join, relative } from 'node:path'
import { LaunchError } from './environment.mjs'

// XXMI 官方发布使用 ECDSA P-384/SHA-256；公钥取自上游 MigotoPackage。
export const xxmiKey = 'MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEYac352uRGKZh6LOwK0fVDW/TpyECEfnRtUp+bP2PJPP63SWOkJ3a/d9pAnPfYezRVJ1hWjZtpRTT8HEAN/b4mWpJvqO43SAEV/1Q6vz9Rk/VvRV3jZ6B/tmqVnIeHKEb'
const loader = '3dmloader.dll'
const libraries = ['d3d11.dll', 'd3dcompiler_47.dll', loader]
const manifestName = 'Manifest.json'
const excluded = new Set(['mods', '.mod', 'shaderfixes', ...libraries])

// 缺项与已有的链接分别处理，不能对悬空链接执行创建或覆盖。
const entryAt = path => lstatSync(path, { throwIfNoEntry: false })

async function folder(path, create = false) {
  // 其他游戏可同时创建公共根；mkdir 之后仍检查最终路径不是链接。
  try {
    if (create) await mkdir(path, { recursive: true, mode: 0o700 })
    if (entryAt(path)?.isDirectory()) return
  } catch (cause) {
    throw new LaunchError(`无法准备 3DMigoto 目录：${path}`, { cause })
  }
  throw new LaunchError(`3DMigoto 需要真实目录：${path}`)
}

function file(path, label = basename(path)) {
  const entry = path && entryAt(path)
  if (!entry?.isFile() || !entry.size) throw new LaunchError(`3DMigoto 缺少有效的 ${label}。`)
  return path
}

// 任务编号来自安装回执的十进制文本，不能转换成 JavaScript 数字。
export function migotoPaths(dataDir, taskId) {
  if (!/^[1-9][0-9]{0,18}$/.test(taskId)) throw new LaunchError('3DMigoto 需要有效的安装任务编号。')
  const root = join(dataDir, '3DMigoto'), game = join(dataDir, 'Game', taskId)
  const task = join(root, taskId), importer = join(task, 'Importer')
  return { root, game, task, importer, ini: join(importer, 'd3dx.ini'), libraries: join(task, 'XXMI'),
    mods: join(game, 'Mod'), disabledMods: join(game, '.Mod'), shaders: join(game, 'ShaderFixes'),
    bridge: join(task, 'ssmt4-bridge.exe') }
}

async function signedLibraries(directory) {
  const text = file(join(directory, manifestName))
  // 只信任固定发布公钥，不能让本地清单同时替换签名和验签密钥。
  if (entryAt(text).size > 65536) throw new LaunchError('XXMI 运行库签名清单过大。')
  const { signatures } = JSON.parse(await readFile(text, 'utf8'))
  const key = createPublicKey({ key: Buffer.from(xxmiKey, 'base64'), format: 'der', type: 'spki' })
  for (const name of libraries) {
    // 验证实际内容，而不是依赖 ZIP 文件名或 Manifest 中自报的版本。
    const signature = signatures?.[name]
    const data = await readFile(file(join(directory, name)))
    if (typeof signature !== 'string' || !verify('sha256', data, key, Buffer.from(signature, 'base64'))) {
      throw new LaunchError(`XXMI 运行库签名无效：${name}。`)
    }
  }
  return { 'd3d11.dll': signatures['d3d11.dll'], 'd3dcompiler_47.dll': signatures['d3dcompiler_47.dll'] }
}

function importerFile(root, path) {
  const name = relative(root, path).toLowerCase()
  // 游戏任务目录由用户管理，资源包不能覆盖其中的 Mod 或执行预启动删除清单。
  if (excluded.has(name) || name === 'core/auto_update.xcmd') return false
  const entry = entryAt(path)
  if (!entry.isDirectory() && !entry.isFile()) throw new LaunchError('导入器资源包不能包含链接或特殊文件。')
  return true
}

async function stageResources(stage, options) {
  const importer = join(stage, 'Importer'), xxmi = join(stage, 'XXMI')
  if (!options.packageDirectory || !options.libraryDirectory || !options.executable) {
    throw new LaunchError('请在 3DMigoto 管理页保存 Bridge 路径并部署 XXMI 核心库和导入器。')
  }
  const source = await realpath(options.packageDirectory)
  // 选择器给出的目录可能是链接；确认一次源目录后，不复制包内链接。
  await folder(join(source, 'Core'))
  file(join(source, 'd3dx.ini'))
  // 必要的 Core 和 d3dx.ini 都从同一个解压目录取，不合并异版本底包。
  await cp(source, importer, { recursive: true, filter: path => importerFile(source, path) })
  await folder(xxmi, true)
  for (const name of [manifestName, ...libraries]) {
    const path = file(join(options.libraryDirectory, name))
    await copyFile(path, join(xxmi, name), constants.COPYFILE_EXCL)
  }
  const signatures = await signedLibraries(xxmi)
  await copyFile(join(xxmi, loader), join(importer, loader), constants.COPYFILE_EXCL)
  await copyFile(file(options.executable, 'ssmt4-bridge.exe'), join(stage, 'ssmt4-bridge.exe'), constants.COPYFILE_EXCL)
  return signatures
}

async function install(paths, options, deployment) {
  // 同一游戏任务已有运行租约；用同深度暂存目录一次发布，不覆盖装好的资源。
  const stage = await mkdtemp(join(paths.root, '.install-'))
  try {
    const signatures = await stageResources(stage, options)
    await linkUserFolders(paths, join(stage, 'Importer'))
    if (deployment) {
      // 版本与文件位置随目录一起发布；部署失败时不会留下可启动的半成品。
      const files = await deploymentFiles(stage, deployment.importerId.toUpperCase())
      const record = JSON.stringify({ ...files, ...deployment }, null, 2)
      await writeFile(join(stage, 'deployment.json'), record, { flag: 'wx', mode: 0o600 })
    }
    const published = rename(stage, paths.task)
    await published
    return signatures
  } finally {
    await rm(stage, { recursive: true, force: true })
  }
}

async function linkFolder(importer, name, directory) {
  const location = join(importer, name), target = relative(importer, directory)
  const entry = entryAt(location)
  // 使用相对链接，主数据目录整体迁移后仍能定位原任务。
  if (!entry) return symlink(target, location, 'dir')
  const previous = entry.isSymbolicLink() && await readlink(location)
  if (previous === target) return
  const legacy = name === 'Mods' && relative(importer, join(dirname(directory), 'Mods'))
  if (!legacy || previous !== legacy) {
    throw new LaunchError(`3DMigoto 导入器中的 ${name} 路径冲突，未覆盖现有文件。`)
  }
  // 只替换旧版本自己创建的链接。启动侧仍使用上游配置中的 Importer/Mods。
  const stage = await mkdtemp(join(importer, '.mod-link-'))
  try {
    const pending = join(stage, name)
    await symlink(target, pending, 'dir')
    await rename(pending, location)
  } finally {
    await rm(stage, { recursive: true, force: true })
  }
}

async function linkUserFolders(paths, importer) {
  for (const [name, directory] of [['Mods', paths.mods], ['ShaderFixes', paths.shaders]]) {
    await folder(directory, true)
    await linkFolder(importer, name, directory)
  }
}

export async function prepareMigotoFiles(paths, options, deployment) {
  await folder(dirname(paths.game))
  await folder(paths.game)
  await folder(paths.root, true)
  const installed = entryAt(paths.task)
  if (!installed) return install(paths, options, deployment)
  if (!installed.isDirectory()) throw new LaunchError('3DMigoto 任务位置不能是链接或文件。')
  if (deployment) throw new LaunchError('任务已有 3DMigoto 部署，请先取消部署。')
  const signatures = await verifyInstallation(paths)
  await linkUserFolders(paths, paths.importer)
  return signatures
}

async function listDeployment(directory, prefix, files) {
  const entries = await readdir(directory, { withFileTypes: true })
  // 不用递归 readdir：某些 Node 版本会枚举目录链接指向的用户文件。
  for (const entry of entries) {
    if (prefix === '' && entry.name.startsWith('.config-')) continue
    const location = join(prefix, entry.name)
    if (entry.isDirectory()) await listDeployment(join(directory, entry.name), location, files)
    else files.add(location)
  }
}

export async function deploymentFiles(task, importer) {
  const installed = new Set(['bridge-config.json', 'deployment.json'])
  await listDeployment(task, '', installed)
  // 这些固定位置由 Bridge 写入，可能在失败或未启用日志时还没有文件。
  const bridgeOutputs = ['Importer/d3d11.dll', 'Importer/d3dcompiler_47.dll', 'bridge/bridge-output.log',
    ...(importer === 'EFMI' ? [] : [`Ini Optimizer/${importer}.json`])]
  return { version: 1, installed: [...installed].sort(), bridgeOutputs }
}

async function verifyInstallation(paths) {
  // 不重新读取用户选中的源路径，允许移走解压后的原始资源包。
  const { importer, libraries: installedLibraries, bridge, ini } = paths
  await folder(importer)
  await folder(installedLibraries)
  file(bridge)
  file(ini)
  const signatures = await signedLibraries(installedLibraries)
  // Bridge 加载 Importer 里的副本，必须与已经验证的运行库内文件一致。
  const loaderCopy = await readFile(file(join(importer, loader)))
  if (!loaderCopy.equals(await readFile(join(installedLibraries, loader)))) throw new LaunchError('3DMigoto 加载器副本与已签名的文件不一致。')
  return signatures
}
