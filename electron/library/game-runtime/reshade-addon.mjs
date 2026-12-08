import { constants } from 'node:fs'
import { lstat, open, realpath, writeFile } from 'node:fs/promises'
import { basename, dirname, join, resolve } from 'node:path'
import { LaunchError } from './environment.mjs'
import { isPe64 } from './options.mjs'

const hostMissing = '需要为此游戏启用支持插件的 64 位 ReShade 6.8.0 或更高版本，并普通启动一次以生成 ReShade.log。'
// 仅识别上游完整构建已有的诊断字符串，不执行或修补被检查的文件。
const fullBuild = "Failed to load add-on from '%s' with error code %lu!"
const limitedBuild = 'because this build of ReShade has only limited add-on functionality.'

// 只检查现有宿主文件的有限头部，不加载模块；空的默认 INI 也合法。
async function header(path, limit) {
  await using file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW)
  const stat = await file.stat()
  if (!stat.isFile()) throw new LaunchError(hostMissing)
  const buffer = Buffer.alloc(Math.min(limit, stat.size))
  const { bytesRead } = await file.read(buffer, 0, buffer.length, 0)
  return { data: buffer.subarray(0, bytesRead), stat }
}

async function dosFile(path, prefix) {
  if (!/^[a-z]:[\\/]/i.test(path) || /[\0\r\n]/.test(path)) throw new LaunchError(hostMissing)
  // 盘符来自同一游戏的 Prefix，不能拿其他容器中的同名 EXE 作证。
  const drive = path[0].toLowerCase()
  const tail = path.slice(3).replaceAll('\\', '/')
  return realpath(drive === 'z' ? resolve('/', tail) : join(prefix, 'dosdevices', `${drive}:`, tail))
}

async function readIni(directory) {
  const path = join(directory, 'ReShade.ini')
  // 没有 INI 是 ReShade 的默认设置，其他读盘错误不能冒充默认值。
  const file = await header(path, 1024 * 1024).catch(error => { if (error.code !== 'ENOENT') throw error })
  if (file && file.stat.size !== file.data.length) throw new LaunchError(hostMissing)
  const bytes = file?.data ?? Buffer.alloc(0)
  const encoding = bytes[0] === 255 && bytes[1] === 254 ? 'utf16le' : 'utf8'
  const lines = bytes.toString(encoding).replace(/^\uFEFF/, '').split(/\r?\n/)
  const fields = new Map()
  let section
  // 保留行号，只替换已保存配置中的插件路径，不重新序列化其他设置。
  for (const [index, line] of lines.entries()) {
    const group = /^\s*\[([^\]]+)\]\s*$/.exec(line)
    if (group) section = group[1].toLowerCase()
    const item = /^\s*(AddonPath|DisabledAddons|BasePath)\s*=\s*(.*?)\s*$/i.exec(line)
    if (item) fields.set(`${section}.${item[1].toLowerCase()}`, { value: item[2], index })
  }
  return { path, bytes, encoding, lines, fields }
}

async function fromBase(value, base, prefix) {
  if (!value) return base
  return /^[a-z]:/i.test(value) ? dosFile(value, prefix) : realpath(resolve(base, value.replaceAll('\\', '/')))
}

export async function sessionAddonConfig(host, root, windowsDirectory) {
  const ini = await readIni(host.base)
  const setting = ini.fields.get('addon.addonpath')
  if (setting?.value !== host.addonSetting) throw new LaunchError('ReShade 插件目录在准备期间已改变，请重新检测。')
  if (setting) ini.lines[setting.index] = `AddonPath=${windowsDirectory}`
  else ini.lines.push('[ADDON]', `AddonPath=${windowsDirectory}`)
  const bom = ini.encoding === 'utf16le' ? '\uFEFF' : ''
  // 只在本次会话选择插件视图；原始配置原样保存用于挂载前比对，从不写回。
  try {
    await Promise.all([writeFile(join(root, 'reshade-input.ini'), ini.bytes, { flag: 'wx' }),
      writeFile(join(root, 'reshade-session.ini'), Buffer.from(bom + ini.lines.join('\r\n'), ini.encoding), { flag: 'wx', mode: 0o400 })])
  } catch (cause) {
    throw new LaunchError('无法为本次启动保存 ReShade 插件目录设置。', { cause })
  }
  return ini.path
}

// 与游戏环境合成采用相同的覆盖顺序：最后一个显式值优先。
export function reshadeBase(launch) {
  return launch.env?.findLast(row => row.key === 'RESHADE_BASE_PATH_OVERRIDE')?.value ?? process.env.RESHADE_BASE_PATH_OVERRIDE
}

async function verifiedHostVersion(executable, base, prefix) {
  // 日志中的宿主和游戏地址必须一起匹配，不能只按发行版本或文件名推断能力。
  const { data, stat } = await header(join(base, 'ReShade.log'), 512 * 1024)
  const log = data.toString('utf8')
  const version = /Initializing crosire's ReShade version '(\d+\.\d+(?:\.\d+)*)' \(64-bit\) loaded from '(.+?)' into '(.+?)' \(0x/i.exec(log)
  if (!version || !log.includes('Searching for add-ons (*.addon, *.addon64) in ')) throw new LaunchError(hostMissing)
  const [major, minor] = version[1].split('.').map(Number)
  if (major < 6 || (major === 6 && minor < 8)) throw new LaunchError(hostMissing)
  // 只消费登记程序自己的日志；仅有 INI 或其他游戏的日志不能证明此游戏已启用。
  if (await dosFile(version[3], prefix) !== executable) throw new LaunchError(hostMissing)
  const dll = await dosFile(version[2], prefix)
  if (dirname(dll) !== dirname(executable) || basename(dll).toLowerCase() !== 'dxgi.dll' || !await isPe64(dll)) throw new LaunchError(hostMissing)
  const host = await header(dll, 32 * 1024 * 1024)
  // 普通和完整构建都会记录搜索目录；外部插件失败的诊断只编译进完整构建。
  if (host.stat.mtimeMs > stat.mtimeMs || host.stat.size > host.data.length) throw new LaunchError(hostMissing)
  if (!host.data.includes(fullBuild) || host.data.includes(limitedBuild)) throw new LaunchError(hostMissing)
  return version[1]
}

export async function reshadeHost(executable, prefix, baseOverride = process.env.RESHADE_BASE_PATH_OVERRIDE) {
  try {
    const body = dirname(executable)
    const local = await readIni(body)
    const base = await fromBase(local.fields.get('install.basepath')?.value || baseOverride, body, prefix)
    const config = base === body ? local : await readIni(base)
    if (/wwmi[-_]dx12/i.test(config.fields.get('addon.disabledaddons')?.value ?? '')) throw new LaunchError('原版 WWMI-DX12 已在 ReShade 中禁用。')
    const version = await verifiedHostVersion(executable, base, prefix)
    const addonSetting = config.fields.get('addon.addonpath')?.value
    const directory = await fromBase(addonSetting, base, prefix)
    if (!(await lstat(directory)).isDirectory()) throw new LaunchError(hostMissing)
    // 外部目录需要一份已存在的配置作为会话挂载点；不能为此向游戏写配置。
    if (directory !== body && !config.bytes.length) throw new LaunchError('请先在该游戏的 ReShade 中保存插件目录，再重新检测。')
    return { version, base, directory, addonSetting }
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(hostMissing, { cause })
  }
}
