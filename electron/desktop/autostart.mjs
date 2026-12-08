import { randomUUID } from 'node:crypto'
import { constants, access, lstat, mkdir, readFile, rename, rm, stat, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, dirname, isAbsolute, join } from 'node:path'
import { bindOperation } from '../shared/business-ipc.mjs'

const filename = 'ssmt4-linux-launcher.desktop'
const owner = 'X-SSMT4-Managed=true'
const installedOwner = 'X-SSMT4-Installed=true'
const flatpakId = 'io.github.SSMT4Linux.SSMT4'

// Exec 的引号转义先于 desktop 字符串转义；百分号必须作为字面量交给宿主。
function quoted(argument) {
  const escaped = argument.replace(/["`$\\]/g, '\\$&').replaceAll('%', '%%')
  return '"' + escaped.replaceAll('\\', '\\\\') + '"'
}

function entry(binary, enabled) {
  if (!isAbsolute(binary) || /[\r\n\0]/.test(binary)) throw new Error('应用路径无法写入桌面启动项')
  // 稳定包装器负责设置工作目录，不把本次挂载点或源码宿主写入登录命令。
  const exec = 'Exec=/usr/bin/env -- ' + quoted(binary)
  return ['[Desktop Entry]', 'Type=Application', 'Name=SSMT4-Linux', owner, exec,
    installedOwner, 'Terminal=false', 'Hidden=' + !enabled, ''].join('\n')
}

async function loginLauncher(root, env) {
  if (env.SSMT4_DESKTOP_PORT || env.FLATPAK_ID === flatpakId) return
  if (env.SSMT4_INSTALLED_LAUNCHER) return env.SSMT4_INSTALLED_LAUNCHER
  // 便携发行包在根目录提供公开入口；不回退到源码树中的 Cargo 构建产物。
  const portable = join(root, 'SSMT4-Linux')
  const file = await stat(portable).catch(error => {
    if (error.code !== 'ENOENT') throw error
  })
  if (file?.isFile()) return portable
}

function unmanagedEntry() {
  return Object.assign(new Error('同名桌面启动项由其他程序管理'), { code: 'AUTOSTART_NOT_MANAGED' })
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

async function writeEntry(file, binary, enabled) {
  const contents = entry(binary, enabled)
  const directory = dirname(file)
  const stage = join(directory, '.' + basename(file) + '.' + randomUUID())
  // 临时文件与目标在同一卷；桌面会话只能读到一份完整、无 shell 拼接的启动项。
  try {
    if (enabled) await access(binary, constants.X_OK)
    await mkdir(directory, { recursive: true, mode: 0o700 })
    await writeFile(stage, contents, { mode: 0o600, flag: 'wx' })
    await rename(stage, file)
  } finally {
    await rm(stage, { force: true })
  }
}

export async function autostart(root, enabled, env = process.env) {
  const installed = await loginLauncher(root, env)
  if (!installed) {
    throw Object.assign(new Error('此运行方式不支持登录自启'), { code: 'AUTOSTART_UNAVAILABLE' })
  }
  // 相对的 XDG 路径不能用作登录配置根，沿用桌面规范规定的 HOME 回退。
  const base = isAbsolute(env.XDG_CONFIG_HOME || '') ? env.XDG_CONFIG_HOME : join(env.HOME || homedir(), '.config')
  const file = join(base, 'autostart', filename)
  const current = await readEntry(file)
  const active = current?.enabled ?? false
  const next = enabled ?? active
  // 保留旧条目的开关状态，仅在启用时将旧源码命令替换为稳定安装入口。
  const migrate = next && !current?.installed
  if (next === active && !migrate) return active
  await writeEntry(file, installed, next)
  // Hidden 条目也会屏蔽同名系统级登录项。
  return next
}

export function bindAutostart(contents, page, { root }) {
  // 读取也排队，快速开关或重新进入页面时能看到前一操作的结果。
  bindOperation(contents, { page, channel: 'ssmt4:autostart', serial: true }, (_event, ...args) => {
    if (args.length > 1 || (args.length && typeof args[0] !== 'boolean')) return null
    return {
      module: 'autostart', event: args.length ? 'save' : 'read', code: 'ELECTRON_PREFERENCES',
      polling: !args.length, failure: '读写登录项失败。',
      // false 是禁用状态，不是取消；不支持自启或条目不归本应用管理也不是故障。
      skip: result => result === null || result?.errorCode === 'AUTOSTART_UNAVAILABLE',
      run: async () => {
        try {
          return await autostart(root, args[0])
        } catch (error) {
          if (error.code === 'AUTOSTART_NOT_MANAGED') return null
          if (error.code === 'AUTOSTART_UNAVAILABLE') return { error: error.message, errorCode: error.code }
          throw error
        }
      },
    }
  })
}
