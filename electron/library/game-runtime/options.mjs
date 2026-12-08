import { access, open, realpath, stat } from 'node:fs/promises'
import { constants } from 'node:fs'
import { isAbsolute, join } from 'node:path'
import { readLocalVersions } from '../proton.mjs'
import { LaunchError } from './environment.mjs'

const collator = new Intl.Collator('en', { numeric: true })
const local = 'local:'
const external = 'path:'
const labels = { dxvk: 'DXVK', vkd3d: 'VKD3D' }
const versions = new Set(['7', '10', '11'])
const screen = /^([1-9][0-9]{0,4})x([1-9][0-9]{0,4})$/i
// 保留旧配置的发行版偏好，新选项可按收据或已导入的实际路径固定一个版本。
const modes = { default: () => true, ge: item => item.familyId === 'ge-proton' || /^GE-Proton/i.test(item.version),
  experimental: item => /^Proton[ -]+Experimental$/i.test(item.version) }

export async function isFile(path, mode = constants.R_OK) {
  try {
    await access(path, mode)
    return (await stat(path)).isFile()
  } catch {
    // 外接盘卸载、目标删改及权限不符都表示该入口当前不可读或不可执行。
    return false
  }
}

export async function isPe64(path) {
  // 不跟随普通文件检查之间替换成设备的入口，也不读取整个游戏或 DLL。
  const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK)
  try {
    if (!(await file.stat()).isFile()) return false
    const header = Buffer.alloc(64)
    if ((await file.read(header, 0, 64, 0)).bytesRead !== 64 || header.readUInt16LE(0) !== 0x5a4d) return false
    const offset = header.readUInt32LE(60)
    if (offset < 64 || (await file.read(header, 0, 26, offset)).bytesRead !== 26) return false
    // PE32+ 也用于 ARM64，必须同时核对 x86-64 Machine 字段。
    return header.readUInt32LE(0) === 0x4550 && header.readUInt16LE(4) === 0x8664 && header.readUInt16LE(24) === 0x20b
  } finally {
    await file.close()
  }
}

export async function directory(path, message) {
  if (isAbsolute(path)) {
    try {
      const real = await realpath(path)
      if ((await stat(real)).isDirectory()) return real
    } catch {
      // 配置路径可能已离线，不能改用另一个目录继续启动。
    }
  }
  throw new LaunchError(message)
}

export async function program(name) {
  // 启动器只在原宿主的绝对 PATH 目录找工具，游戏工作目录不能改变搜索范围。
  const paths = (process.env.PATH ?? '').split(':').filter(isAbsolute)
  for (const path of paths) {
    const candidate = join(path, name)
    if (await isFile(candidate, constants.X_OK)) return realpath(candidate)
  }
  throw new LaunchError('缺少运行工具：' + name)
}

async function installed(root, kind) {
  // 版本号按数字片段排序，使用安装 ID 或路径作为同版本时的稳定次序。
  const { versions } = await readLocalVersions(root, kind)
  return versions.filter(item => !item.missing && item.packageType !== 'source').sort((a, b) =>
    collator.compare(b.version, a.version) || Number(b.managed) - Number(a.managed) || a.path.localeCompare(b.path, 'en'))
}

function pinned(items, choice) {
  // 路径模式只匹配外部登记，受管组件数据根变动后仍从收据还原位置。
  if (choice.startsWith(local)) return items.find(item => item.managed && local + item.id === choice)
  if (choice.startsWith(external)) return items.find(item => !item.managed && external + item.path === choice)
}

export async function resolveProton(root, settings) {
  const { version } = settings
  const unavailable = '所选 Proton 不可用，请安装或重新选择本机版本。'
  const path = version === 'custom' ? settings.directory : await protonFromLibrary(root, version)
  const real = await directory(path ?? '', unavailable)
  // UMU 用清单找到匹配的 Steam Linux Runtime，可执行脚本单独存在仍无法启动游戏。
  if (!await supportsUmu(real)) {
    throw new LaunchError('Proton 目录需要可执行的 proton 和 toolmanifest.vdf。')
  }
  return real
}

async function supportsUmu(path) {
  return await isFile(join(path, 'proton'), constants.X_OK) && await isFile(join(path, 'toolmanifest.vdf'))
}

async function protonFromLibrary(root, version) {
  const items = await installed(root, 'proton')
  if (!Object.hasOwn(modes, version)) return pinned(items, version)?.path
  // 发行版偏好可以跳过已损坏或不完整的安装；手选版本则必须按原选择验证。
  for (const item of items.filter(modes[version])) {
    if (await supportsUmu(item.path)) return item.path
  }
}

export async function resolveGraphics(root, runtime) {
  // WineD3D 回退也会关闭 Proton 的 VKD3D，保留选项供切回后使用。
  if (runtime.dxvk.version === 'disabled') return {}
  const [dxvk, vkd3d] = await Promise.all([
    graphicsChoice(root, 'dxvk', runtime),
    runtime.proton.disableD3d12 ? undefined : graphicsChoice(root, 'vkd3d', runtime),
  ])
  return { dxvk, vkd3d }
}

export async function graphicsChoice(root, kind, runtime) {
  const { version } = runtime[kind]
  if (version === 'disabled') return { disabled: true }
  const preferLocal = kind === 'dxvk' ? runtime.installDxvk : runtime.installVkd3d
  if (version === 'bundled' || (version === 'auto' && !preferLocal)) return
  const items = await installed(root, kind)
  // 旧版“安装”勾选在自动模式下使用已安装版本；下载始终沿用组件管理器。
  const selected = version === 'auto' ? items[0] : pinned(items, version)
  const message = '请为游戏安装或重新选择所需的 ' + labels[kind] + ' 版本。'
  if (!selected?.managed) throw new LaunchError(message)
  return { path: await directory(selected.path, message), version: selected.version }
}

export async function configFile(path, message, mode = constants.R_OK) {
  if (!path) return undefined
  if (!isAbsolute(path) || !await isFile(path, mode)) throw new LaunchError(message)
  return realpath(path)
}

function gamescopeArguments(proton) {
  const { gamescopeResolution, gamescopeRefresh, gamescopeFullscreen } = proton
  const args = []
  if (gamescopeResolution) {
    const size = screen.exec(gamescopeResolution.trim())
    if (!size) throw new LaunchError('Gamescope 分辨率须使用宽度x高度格式。')
    args.push('-w', size[1], '-h', size[2])
  }
  // 旧草稿允许小数，Gamescope 的 -r 只接受整数 Hz。
  if (gamescopeRefresh >= 0.5) args.push('-r', String(Math.round(gamescopeRefresh)))
  if (gamescopeFullscreen) args.push('-f')
  return args
}

async function wrappers(proton) {
  const args = gamescopeArguments(proton)
  // Gamescope 先建立会话，MangoHud 和 GameMode 再包裹游戏命令。
  const result = args.length ? [await program('gamescope'), ...args, '--'] : []
  if (proton.gameMode) result.push(await program('gamemoderun'))
  if (proton.mangoHud) result.push(await program('mangohud'))
  return result
}

export function dx11Resolution({ proton }, launch) {
  // Gamescope 的 -w/-h 是交给游戏的虚拟屏幕；无法确定它或手动改选的显示器时，保留 INI 原值。
  const customDisplay = launch.env.some(({ key }) => key === 'DISPLAY' || key === 'WAYLAND_DISPLAY')
  const ownScreen = proton.gamescopeFullscreen || proton.gamescopeRefresh >= 0.5 || customDisplay
  const size = proton.gamescopeResolution.trim() || (!ownScreen && process.env.SSMT4_GAME_DISPLAY_SIZE)
  const match = size && screen.exec(size)
  if (match) return { width: Number(match[1]), height: Number(match[2]) }
}

export async function prepareProton(root, config, context) {
  const { files, prefixPath } = context
  const { proton, dxvk } = config.runtime
  if (!versions.has(proton.windows)) throw new LaunchError('请选择有效的 Windows 版本。')
  const [umu, tool, graphics, dxvkConfig, registry, wrapperCommands, prefix] = await Promise.all([
    proton.pressureVessel === false ? undefined : program('umu-run'),
    resolveProton(root, proton), resolveGraphics(root, config.runtime),
    configFile(dxvk.version === 'disabled' ? '' : dxvk.configFile, 'DXVK 配置文件不可读。'),
    configFile(proton.registryFile, '游戏注册表文件不可读。'), wrappers(proton),
    directory(prefixPath, '游戏的 Wine Prefix 不可用。'),
  ])
  Object.assign(files, { proton: tool, prefix, graphics, dxvkConfig })
  return { registry, umu, wrapperCommands, windows: proton.windows }
}
