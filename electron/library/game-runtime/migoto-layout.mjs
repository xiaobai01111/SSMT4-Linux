import { constants, lstatSync } from 'node:fs'
import { copyFile, cp, mkdir, mkdtemp, readFile, readdir, readlink, realpath, rename, rm, symlink, writeFile } from 'node:fs/promises'
import { createPublicKey, verify } from 'node:crypto'
import { basename, dirname, join, relative } from 'node:path'
import { LaunchError } from './environment.mjs'

// XXMI 官方发布使用 ECDSA P-384/SHA-256；公钥取自上游 MigotoPackage。
const xxmiKey = createPublicKey({
  key: Buffer.from('MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEYac352uRGKZh6LOwK0fVDW/TpyECEfnRtUp+bP2PJPP63SWOkJ3a/d9pAnPfYezRVJ1hWjZtpRTT8HEAN/b4mWpJvqO43SAEV/1Q6vz9Rk/VvRV3jZ6B/tmqVnIeHKEb', 'base64'),
  format: 'der', type: 'spki',
})
// XXMI 保存验签和迁移所用的源库；Importer 下的私有副本供注入器加载。
const libraries = ['d3d11.dll', 'd3dcompiler_47.dll', '3dmloader.dll']
const manifestName = 'Manifest.json'
const userFolders = ['mods', '.mod', 'shaderfixes']
const excluded = new Set([...userFolders, ...libraries])
const bridgeLog = 'bridge/bridge-output.log'
const privateLibrary = name => `Importer/${name}`
const libraryEntries = libraries.map(privateLibrary)
const redeploy = (message, options) => new LaunchError(`${message} 请在 3DMigoto 管理页取消旧部署后重新部署。`, options)
const deployFirst = '请先在 3DMigoto 管理中部署当前游戏的 DX11 资源。'

// 缺项与已有的链接分别处理，不能对悬空链接执行创建或覆盖。
export const entryAt = path => lstatSync(path, { throwIfNoEntry: false })

export async function folder(path, create = false) {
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
  // 不跟随链接；空文件、目录或链接都不能充当有效的运行资源。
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

async function readSignedLibrary(path, signature) {
  const data = await readFile(file(path))
  if (typeof signature !== 'string' || !verify('sha256', data, xxmiKey, Buffer.from(signature, 'base64'))) {
    throw new LaunchError(`XXMI 运行库签名无效：${path}。`)
  }
  return data
}

async function signedLibraries(directory) {
  const text = file(join(directory, manifestName))
  // 只信任固定发布公钥，不能让本地清单同时替换签名和验签密钥。
  if (entryAt(text).size > 65536) throw new LaunchError('XXMI 运行库签名清单过大。')
  const { signatures } = JSON.parse(await readFile(text, 'utf8')) ?? {}
  for (const name of libraries) await readSignedLibrary(join(directory, name), signatures?.[name])
  return Object.fromEntries(libraries.map(name => [name, signatures[name]]))
}

function importerFile(root, path) {
  const name = relative(root, path).toLowerCase()
  // 游戏任务目录由用户管理，资源包不能覆盖其中的 Mod 或执行预启动删除清单。
  if (excluded.has(name) || name === 'core/auto_update.xcmd') return false
  const entry = entryAt(path)
  if (!entry.isDirectory() && !entry.isFile()) throw new LaunchError('导入器资源包不能包含链接或特殊文件。')
  return true
}

async function importerSource(path) {
  // 选择的根可通过链接访问；所需目录和配置必须来自同一个解压目录。
  const source = await realpath(path)
  await folder(join(source, 'Core'))
  file(join(source, 'd3dx.ini'))
  return source
}

function hasInstalledTask(task) {
  const entry = entryAt(task)
  if (entry && !entry.isDirectory()) throw new LaunchError('3DMigoto 任务位置不能是链接或文件。')
  return Boolean(entry)
}

async function checkInstalledLibraries(paths, importerId) {
  // 和启动流程一样先核对旧回执，但预检保持只读，不补齐缺项。
  await installedReceipt(paths.task, importerId)
  const { signatures, missing } = await verifyLibraries(paths)
  if (missing.length) throw redeploy(`3DMigoto 私有运行库缺少已签名副本：${missing.join('、')}。`)
  return signatures
}

export async function checkDx11Files(paths, { importer }, kind) {
  if (!await deployedTask(paths)) throw new LaunchError(deployFirst)
  // 已部署的副本不依赖原始解压路径。预检不会创建部署。
  return kind === 'bridge' ? file(paths.bridge) : checkInstalledLibraries(paths, importer)
}

async function deployedTask(paths) {
  if (!paths || !entryAt(paths.root)) return false
  await folder(paths.root)
  return hasInstalledTask(paths.task)
}

async function stageResources(stage, options) {
  const importer = join(stage, 'Importer'), xxmi = join(stage, 'XXMI')
  if (!options.packageDirectory || !options.libraryDirectory || !options.executable) {
    throw new LaunchError('请在 3DMigoto 管理页保存 Bridge 路径并部署 XXMI 核心库和导入器。')
  }
  const source = await importerSource(options.packageDirectory)
  await cp(source, importer, { recursive: true, filter: path => importerFile(source, path) })
  await folder(xxmi, true)
  for (const name of [manifestName, ...libraries]) {
    const path = file(join(options.libraryDirectory, name))
    await copyFile(path, join(xxmi, name), constants.COPYFILE_EXCL)
  }
  // 验签针对即将发布的暂存副本，而非原始解压目录。
  const signatures = await signedLibraries(xxmi)
  for (const name of libraries) await copyFile(join(xxmi, name), join(importer, name), constants.COPYFILE_EXCL)
  await copyFile(file(options.executable, 'ssmt4-bridge.exe'), join(stage, 'ssmt4-bridge.exe'), constants.COPYFILE_EXCL)
  return signatures
}

function writeDeploymentReceipt(directory, receipt) {
  return writeFile(join(directory, 'deployment.json'), JSON.stringify(receipt, null, 2), { flag: 'wx', mode: 0o600 })
}

export async function stageMigotoFiles(paths, stage, options, metadata = {}) {
  // Rust 固定暂存目录并发布所有权证明；工作器只写经验证的部署正文。
  if (await deployedTask(paths)) throw new LaunchError('任务已有 3DMigoto 部署，请先取消部署。')
  await folder(dirname(paths.game))
  await folder(paths.game)
  await folder(stage)
  const signatures = await stageResources(stage, options)
  await linkUserFolders(paths, join(stage, 'Importer'))
  const files = await deploymentFiles(stage)
  await writeDeploymentReceipt(stage, { ...metadata, ...files })
  return signatures
}

async function linkFolder(importer, [name, directory], finalImporter) {
  await folder(directory, true)
  const location = join(importer, name), target = relative(finalImporter, directory)
  const entry = entryAt(location)
  // 使用相对链接，主数据目录整体迁移后仍能定位原任务。
  if (!entry) return symlink(target, location, 'dir')
  const previous = entry.isSymbolicLink() && await readlink(location)
  if (previous === target) return
  const legacy = name === 'Mods' && relative(finalImporter, join(dirname(directory), 'Mods'))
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
  for (const entry of [['Mods', paths.mods], ['ShaderFixes', paths.shaders]]) {
    await linkFolder(importer, entry, paths.importer)
  }
}

// 启动只复用已经发布的部署；导入器编号用于兼容性核对。
export async function prepareMigotoFiles(paths, importerId = '') {
  if (!await deployedTask(paths)) throw new LaunchError(deployFirst)
  file(paths.bridge)
  const record = await installedReceipt(paths.task, importerId)
  const verified = await verifyLibraries(paths)
  await migrateLibraries(paths, record, verified)
  await linkUserFolders(paths, paths.importer)
  return verified.signatures
}

async function listDeployment(directory, prefix, files) {
  const entries = await readdir(directory, { withFileTypes: true })
  // 不用递归 readdir：某些 Node 版本会枚举目录链接指向的用户文件。
  for (const entry of entries) {
    // 配置和回执的暂存目录不属于已发布部署。
    if (prefix === '' && entry.name.startsWith('.config-')) continue
    // 对用户目录只登记入口链接本身；旧部署里的真实用户目录不归应用清理。
    if (prefix === 'Importer' && userFolders.includes(entry.name.toLowerCase()) && !entry.isSymbolicLink()) continue
    const location = join(prefix, entry.name)
    if (entry.isDirectory()) await listDeployment(join(directory, entry.name), location, files)
    else files.add(location)
  }
}

export async function deploymentFiles(task) {
  const installed = new Set(['deployment.json'])
  await listDeployment(task, '', installed)
  // 新 Bridge 只写 stdout；旧回执上登记过的日志仍按原范围处理。
  return { version: 1, installed: [...installed].sort(), bridgeOutputs: [] }
}

async function installedReceipt(task, importerId) {
  const path = join(task, 'deployment.json')
  // 无回执的旧部署仍可使用，但没有记录可证明缺失副本的归属。
  if (!entryAt(path)) return
  let record
  try {
    record = JSON.parse(await readFile(file(path), 'utf8'))
  } catch (cause) {
    throw redeploy('3DMigoto 部署记录无效。', { cause })
  }
  if (record?.version !== 1 || !Array.isArray(record.installed) || !Array.isArray(record.bridgeOutputs)
    || (record.importerId != null && typeof record.importerId !== 'string')) throw redeploy('3DMigoto 部署记录无效。')
  if (record.importerId && importerId && record.importerId.toLowerCase() !== importerId.toLowerCase()) {
    throw redeploy('已部署的 3DMigoto 导入器与游戏不匹配。')
  }
  return record
}

async function verifyLibraries(paths) {
  // 已安装部署只使用其自带的清单与库，原始解压目录可以已被移走。
  try {
    const { importer, libraries: installedLibraries, ini } = paths
    await folder(importer)
    await folder(installedLibraries)
    file(ini)
    const signatures = await signedLibraries(installedLibraries)
    // Wine 不区分大小写；不能让异名副本遮盖验签对象。
    for (const name of await readdir(importer)) {
      const lower = name.toLowerCase()
      if (name !== lower && libraries.includes(lower)) throw new LaunchError(`3DMigoto 私有运行库路径冲突：${name}。`)
    }
    const missing = []
    for (const name of libraries) {
      const path = join(importer, name)
      // 悬空链接也是占位，必须按无效文件拒绝，不能当作缺项。
      if (entryAt(path)) await readSignedLibrary(path, signatures[name])
      else missing.push(name)
    }
    return { signatures, missing }
  } catch (cause) {
    throw redeploy(cause.message, { cause })
  }
}

async function restoreLibrary(paths, name, signature) {
  // 写入前重新验签；独占新建不覆盖检查后才出现的文件或链接。
  const data = await readSignedLibrary(join(paths.libraries, name), signature)
  return writeFile(join(paths.importer, name), data, { flag: 'wx' })
}

async function migrateLibraries(paths, record, { signatures, missing }) {
  // 先确认全部缺项的归属，再写入任何私有副本。
  const unowned = missing.find(name => !record?.installed.includes(privateLibrary(name))
    && !record?.bridgeOutputs.includes(privateLibrary(name)))
  if (unowned) throw redeploy(`3DMigoto 私有运行库缺少能确认归属的副本：${unowned}。`)
  for (const name of missing) await restoreLibrary(paths, name, signatures[name])
  if (!record) return
  const bridgeOutputs = record.bridgeOutputs.filter(path => path === bridgeLog)
  if (bridgeOutputs.length === record.bridgeOutputs.length) return
  // 只迁移旧回执明确登记且已经验签的库，不扫描既有部署来推断归属。
  const installed = [...new Set([...record.installed, ...record.bridgeOutputs.filter(path => libraryEntries.includes(path))])].sort()
  // 先写入暂存回执；改写未发布时保留旧回执。
  const pending = await mkdtemp(join(paths.task, '.config-'))
  try {
    const path = join(pending, 'deployment.json')
    await writeDeploymentReceipt(pending, { ...record, installed, bridgeOutputs })
    await rename(path, join(paths.task, 'deployment.json'))
  } finally {
    await rm(pending, { recursive: true, force: true })
  }
}
