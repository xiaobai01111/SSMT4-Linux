import { randomUUID } from 'node:crypto'
import { constants, access, lstat, mkdir, readFile, rename, rm, stat, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, dirname, isAbsolute, join } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

const filename = 'ssmt4-linux-launcher.desktop'
// 要与 Electron 的 desktopName 一致，Wayland 桌面按此 ID 查找应用图标。
const launcher = 'ssmt4-linux.desktop'
const owner = 'X-SSMT4-Managed=true'
const installedOwner = 'X-SSMT4-Installed=true'
const flatpakId = 'io.github.SSMT4Linux.SSMT4'

// Exec 的引号转义先于 desktop 字符串转义；百分号必须作为字面量交给宿主。
function quoted(argument) {
  const escaped = argument.replace(/["`$\\]/g, '\\$&').replaceAll('%', '%%')
  return '"' + escaped.replaceAll('\\', '\\\\') + '"'
}

function desktopValue(value) {
  return value.replaceAll('\\', '\\\\').replaceAll(' ', '\\s').replaceAll('\t', '\\t')
}

async function entry(root, setting, { args, installed }) {
  // 静态源码入口不能误用开发会话传入的 Debug 路径。
  const binary = installed || (args === 'desktop' ? join(root, 'target/release/ssmt4-linux') : helperPath(root))
  if ((installed && !isAbsolute(binary)) || /[\r\n\0]/.test(installed ? binary : root + binary)) {
    throw new Error('应用路径无法写入桌面启动项')
  }
  if ((installed || args === 'desktop') && setting !== 'Hidden=true') await access(binary, constants.X_OK)
  // AppImage 挂载点与 Snap 修订路径可能变化，工作目录和资源都由安装包装器处理。
  const layout = installed ? [installedOwner]
    : ['Path=' + desktopValue(root), 'Icon=' + desktopValue(join(root, 'public/icon.png'))]
  const exec = 'Exec=/usr/bin/env -- ' + quoted(binary) + (args ? ' ' + args : '')
  return ['[Desktop Entry]', 'Type=Application', 'Name=SSMT4 Linux', owner, exec,
    ...layout, 'Terminal=false', setting, ''].join('\n')
}

async function hasStaticPage(root) {
  const page = await stat(join(root, '.output/public/index.html')).catch(error => {
    if (error.code !== 'ENOENT') throw error
  })
  return page?.isFile() === true
}

function unmanagedEntry(message = '同名桌面启动项由其他程序管理') {
  return Object.assign(new Error(message), { code: 'AUTOSTART_NOT_MANAGED' })
}

// 系统设置工具可能通过不同的键停用登录项，界面以文件中的实际值为准。
async function readEntry(file) {
  try {
    if (!(await lstat(file)).isFile()) throw unmanagedEntry()
    const contents = await readFile(file, 'utf8')
    const lines = contents.split(/\r?\n/)
    if (!lines.includes(owner)) throw unmanagedEntry()
    return {
      enabled: !/^(Hidden=true|X-GNOME-Autostart-enabled=false)\s*$/m.test(contents),
      installed: lines.includes(installedOwner),
    }
  } catch (error) {
    if (error.code === 'ENOENT') return null
    throw error
  }
}

async function writeEntry(file, contents) {
  const directory = dirname(file)
  const stage = join(directory, '.' + basename(file) + '.' + randomUUID())
  // 临时文件与目标在同一卷；桌面会话只能读到一份完整、无 shell 拼接的启动项。
  try {
    await mkdir(directory, { recursive: true, mode: 0o700 })
    await writeFile(stage, contents, { mode: 0o600, flag: 'wx' })
    await rename(stage, file)
  } finally {
    await rm(stage, { force: true })
  }
}

export async function installDesktopLauncher(root, env = process.env) {
  const base = isAbsolute(env.XDG_DATA_HOME || '') ? env.XDG_DATA_HOME : join(env.HOME || homedir(), '.local/share')
  const file = join(base, 'applications', launcher)
  // 启动器只打开静态产物，不在应用菜单中启动开发构建。
  if (!await hasStaticPage(root)) throw new Error('请先运行 pnpm generate')
  await readEntry(file)
  await writeEntry(file, await entry(root, 'StartupWMClass=ssmt4-linux', { args: 'desktop' }))
  return file
}

export async function autostart(root, enabled, env = process.env) {
  if (env.FLATPAK_ID === flatpakId) {
    throw Object.assign(new Error('Flatpak 版本不支持登录自启'), { code: 'AUTOSTART_UNAVAILABLE' })
  }
  const installed = env.SSMT4_INSTALLED_LAUNCHER
  // 相对的 XDG 路径不能用作登录配置根，沿用桌面规范规定的 HOME 回退。
  const base = isAbsolute(env.XDG_CONFIG_HOME || '') ? env.XDG_CONFIG_HOME : join(env.HOME || homedir(), '.config')
  const file = join(base, 'autostart', filename)
  const current = await readEntry(file)
  const active = current?.enabled ?? false
  const next = enabled ?? active
  // 保留旧条目的开关状态，仅在启用时将旧源码命令替换为稳定安装入口。
  const migrate = installed && next && !current?.installed
  if (next === active && !migrate) return active
  if (!installed && current?.installed) throw unmanagedEntry('请从已安装的应用修改登录启动项')
  // 源码未生成静态页面时，仍通过 Rust 打开完整开发桌面会话。
  const args = installed ? '' : await hasStaticPage(root) ? 'desktop' : 'dev cargo run'
  await writeEntry(file, await entry(root, 'Hidden=' + !next, { args, installed }))
  // Hidden 条目也会屏蔽同名系统级登录项。
  return next
}

export function bindAutostart(contents, page, { root }) {
  let pending = Promise.resolve()
  contents.ipc.handle('ssmt4:autostart', (event, ...args) => {
    if (!authorizedFrame(contents, page, event) || args.length > 1) return null
    if (args.length && typeof args[0] !== 'boolean') return null
    // 读取也排队，快速开关或重新进入页面时能看到前一操作的结果。
    const trace = operation(contents, { module: 'autostart', event: args.length ? 'save' : 'read', code: 'ELECTRON_PREFERENCES' }, !args.length)
    pending = pending.then(async () => trace.success(await autostart(root, args[0]), true))
      .catch(error => {
        if (error.code === 'AUTOSTART_NOT_MANAGED') return null
        if (error.code === 'AUTOSTART_UNAVAILABLE') return { error: error.message, errorCode: error.code }
        return trace.failure(error, { message: '读写登录项失败。' })
      })
    return pending
  })
}
