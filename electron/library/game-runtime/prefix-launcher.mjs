import { realpath } from 'node:fs/promises'
import { basename, extname, isAbsolute, join } from 'node:path'
import { LaunchError } from './environment.mjs'
import { isFile } from './options.mjs'

const windowsDevice = /^(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³])(?: *\.|$)/i
const forbidden = /[<>:"\\|?*\p{Cc}]|[. ]$/u

function validPath(path) {
  // Prefix 文件路径与 Windows 正文路径使用同样的分量规则，不规范化后再接受。
  return typeof path === 'string' && extname(path).toLowerCase() === '.exe' && path.split('/').every(part =>
    part && Buffer.byteLength(part) <= 255 && !forbidden.test(part) && !windowsDevice.test(part))
}

function existingPath(path) {
  // 外接盘卸载或文件被删后，此候选不再可用。
  return realpath(path).catch(() => '')
}

function inside(root, path) {
  return path.startsWith(root === '/' ? root : root + '/')
}

async function installedLauncher(path, filename, game) {
  if (!isAbsolute(path) || basename(path).toLowerCase() !== filename) return
  const resolved = await existingPath(path)
  // 链接的两端都要匹配配置文件名，不能借同名链接启动安装包或游戏。
  if (resolved && resolved !== game && basename(resolved).toLowerCase() === filename && await isFile(resolved)) return resolved
}

async function findLauncher(prefix, { prefixLauncher: { path }, publisherExact: exact }, game) {
  const root = await existingPath(prefix)
  if (!root) return
  const filename = basename(path).toLowerCase()
  // UMU 的 Wine 根和 Steam 的 pfx 布局均可用，但链接不能把自动查找引出本次 Prefix。
  for (const layout of ['drive_c', 'pfx/drive_c']) {
    const declaredDrive = join(root, layout)
    const drive = await existingPath(declaredDrive)
    if (!inside(root, drive) || (exact && drive !== declaredDrive)) continue
    const declared = join(drive, path)
    const entry = await installedLauncher(declared, filename, game)
    if (entry && inside(drive, entry) && (!exact || entry === declared)) return entry
  }
}

async function automaticLauncher(target, prefix, game) {
  const { prefixLauncher: { name }, imported } = target
  if (!prefix || !isAbsolute(prefix)) throw new LaunchError('游戏的 Wine Prefix 不可用。')
  const found = await findLauncher(prefix, target, game)
  if (found) return found
  // 独立导入没有下载收据，不能把用户引向受管安装的下载动作。
  const instructions = imported ? '请按发行方说明将启动器安装到此游戏的 Proton Prefix'
    : '请在应用的游戏设置中下载启动器，并安装到游戏的 Proton Prefix'
  throw new LaunchError(`未找到“${name}”。${instructions}：${prefix}`)
}

export async function prefixLauncherEntry(target, config, prefix) {
  const { name, path } = target.prefixLauncher
  // worker 是最后一层路径解析；无效声明是错误，不得退回直接运行游戏。
  if (typeof name !== 'string' || !name.trim() || /\p{Cc}/u.test(name) || !validPath(path)) {
    throw new LaunchError('游戏资源中的 Prefix 启动器配置无效。')
  }
  if (config.runtime.mode !== 'proton') throw new LaunchError(`启动“${name}”需要 Proton 运行环境。`)
  const game = await existingPath(join(target.gameDir, target.entry))
  const custom = config.launch.executable
  if (custom) {
    const filename = basename(path)
    const chosen = await installedLauncher(custom, filename.toLowerCase(), game)
    if (chosen) return chosen
    throw new LaunchError(`请选择“${name}”已安装的 ${filename}，或清空主程序使用默认位置；不要选择安装包或游戏本体。`)
  }
  return automaticLauncher(target, prefix, game)
}

export function checkPrefixLauncherOptions(target, args) {
  const launcher = target?.prefixLauncher
  if (!launcher) return
  if (target.launcher) {
    throw new LaunchError(`请移除额外的 Windows 启动前置，通过“${launcher.name}”开始游戏。`)
  }
  // 启动器自己启动游戏，只允许传给外层包装器的参数。
  if (args.length) throw new LaunchError(`请清空游戏启动参数并关闭强制 DX12，通过“${launcher.name}”开始游戏。`)
}
