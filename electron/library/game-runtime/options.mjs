import { access, realpath, stat } from 'node:fs/promises'
import { constants } from 'node:fs'
import { isAbsolute, join } from 'node:path'
import { readLocalVersions } from '../proton.mjs'
import { LaunchError } from './environment.mjs'

const collator = new Intl.Collator('en', { numeric: true })
const local = 'local:'
const external = 'path:'
const labels = { dxvk: 'DXVK', vkd3d: 'VKD3D' }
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

async function graphicsChoice(root, kind, runtime) {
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
