import defaults from '../../shared/game-runtime-defaults.json' with { type: 'json' }
import { parseArguments } from './arguments.mjs'
import { LaunchError, validateGameVariable } from './environment.mjs'

const launchDefaults = { executable: '', args: '', cwd: '', prefix: '', preScript: '', postScript: '', migotoEnabled: false, migotoMode: 'dx11', env: [] }
const modes = new Set(['native', 'proton'])
const invalid = () => new LaunchError('已保存的游戏配置无效，请重新保存。')

function object(value) { return value && Object.getPrototypeOf(value) === Object.prototype }

function scalar(fallback, value) {
  if (typeof fallback !== typeof value) throw invalid()
  // NUL 不能进入 argv 或进程环境。数字上限沿用图形组件配置的有符号整数范围。
  if (typeof value === 'string' && value.includes('\0')) throw invalid()
  if (typeof value === 'number' && !(value >= 0 && value <= 0x7fffffff)) throw invalid()
  return value
}

function readValue(fallback, value) {
  if (value === undefined) return fallback
  if (Array.isArray(fallback)) {
    if (!Array.isArray(value)) throw invalid()
    return value.map(row => readFields({ key: '', value: '' }, row))
  }
  if (typeof fallback === 'object') return readFields(fallback, value)
  return scalar(fallback, value)
}

function readFields(template, record = {}) {
  if (!object(record)) throw invalid()
  // 由应用模板枚举字段，保留旧配置的缺省语义，也拒绝组内错误的类型。
  return Object.fromEntries(Object.entries(template).map(([key, fallback]) =>
    [key, readValue(fallback, Object.hasOwn(record, key) ? record[key] : undefined)]))
}

function readLaunch(input) {
  const launch = readFields(launchDefaults, input)
  // 旧存档沿用 DX11；显式的未知值不能被当成可回退的旧配置。
  if (!['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12'].includes(launch.migotoMode)) throw invalid()
  return launch
}

export function launchValidationError(input) {
  // 保存只检查与机器无关的语法和环境变量，不探测文件、包装程序或运行时。
  try {
    const { args, env } = readLaunch(input)
    parseArguments(args)
    for (const { key, value } of env) validateGameVariable(key, value)
    return null
  } catch (cause) {
    if (!(cause instanceof LaunchError)) throw cause
    return cause.message
  }
}

export function readLaunchRequest(profile) {
  // 未保存过的游戏使用缺省值；JSON 不是普通对象时不能作为游戏配置解释。
  const data = profile ?? {}
  if (!object(data)) throw invalid()
  const launch = readLaunch(data.launch)
  const common = readFields({ mode: defaults.mode, steamAppId: defaults.steamAppId }, data.runtime)
  if (!modes.has(common.mode)) throw invalid()
  // Linux 原生运行只读取共同选项；兼容层配置允许保留到下次改回 Proton 时使用。
  const runtime = common.mode === 'proton' ? readFields(defaults, data.runtime) : common
  return { runtime, launch }
}
