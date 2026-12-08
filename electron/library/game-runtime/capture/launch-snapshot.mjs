import { basename } from 'node:path'
import { credentialName, hasCredential, hidden, publicValues } from './public-values.mjs'

const truncated = '[TRUNCATED]'
const controls = /[\p{Cc}\p{Cf}\u2028\u2029]/gu

// 除了本次显式写入的变量，只额外记录已知兼容层变量。
const compatibility = ['WINEPREFIX', 'PROTONPATH', 'PROTON_VERB', 'GAMEID', 'SteamAppId', 'SteamGameId',
  'PROTON_LOG', 'PROTON_LOG_DIR', 'WINEDEBUG', 'WINEDLLOVERRIDES', 'PROTON_USE_WINED3D',
  'DXVK_LOG_LEVEL', 'DXVK_LOG_PATH', 'DXVK_NVAPI_LOG_LEVEL', 'VKD3D_DEBUG', 'VKD3D_LOG_FILE',
  'VKD3D_CONFIG', 'VKD3D_FEATURE_LEVEL', 'VKD3D_SHADER_CACHE_PATH']
const maximum = 128
// 按转义后的 UTF-8 字节限长；八项加页头仍低于 Rust 的 4096 字节正文预算。
const scalarBytes = 384
const nameBytes = 160
const argumentSection = { event: 'launch_arguments', label: 'argv', size: 8 }
const environmentSection = { event: 'launch_environment', label: 'env', size: 4 }

// 每项独立加引号；补充 JSON 不会转义的行分隔符和不可见控制字符。
function escapeControls(text) {
  return text.replace(controls, char =>
    char.split('').map(unit => '\\u' + unit.charCodeAt(0).toString(16).padStart(4, '0')).join(''))
}

function quote(value) {
  return escapeControls(JSON.stringify(value))
}

function displayValue(value, isPrivate) {
  if (isPrivate(value)) return hidden
  if (value.length > scalarBytes) return truncated
  const text = quote(value)
  return Buffer.byteLength(text) <= scalarBytes ? text : truncated
}

// 生命周期摘要使用文件名；实际命令页另行显示完整实参。
export function programName(path, isPrivate = hasCredential) {
  const name = basename(path)
  if (isPrivate(name)) return hidden
  if (name.length > nameBytes) return truncated
  const text = escapeControls(name)
  return Buffer.byteLength(text) <= nameBytes ? text : truncated
}

function argumentsSnapshot(command, { hiddenArguments, isPrivate }) {
  const rows = [], count = Math.min(command.length, maximum)
  // 索引从真实 spawn 程序开始，不用下游应用的路径替换任何槽位。
  for (let index = 0; index < count; index++) {
    rows.push(hiddenArguments.has(index) ? hidden : displayValue(command[index], isPrivate))
  }
  return rows
}

function environmentEntry(key, value, isPrivate) {
  // Node 不向子进程传递 undefined；空字符串则真实存在。
  const sensitive = credentialName(key) || isPrivate(key)
  const name = sensitive ? hidden : key.length <= nameBytes ? escapeControls(key) : truncated
  return name + '=' + (value === undefined ? '[MISSING]' : sensitive ? hidden : displayValue(String(value), isPrivate))
}

function environmentKeys(plan, requested) {
  const configured = plan.config.launch.env.map(({ key }) => key).filter(Boolean)
  // 取交付来源的并集，而不是遍历整个环境。
  return new Set([...(plan.envProvenance?.keys ?? []), ...requested, ...(plan.proton ? compatibility : []), ...configured])
}

function environmentRows(keys, env, isPrivate) {
  const rows = []
  for (const key of keys) {
    if (rows.length === maximum) break
    rows.push(environmentEntry(key, Object.hasOwn(env, key) ? env[key] : undefined, isPrivate))
  }
  return rows
}

function* pages({ event, label, size }, rows, total) {
  const omitted = total - rows.length
  // 空页也区分「该次没有环境项」与旧记录中根本没有快照。
  for (let start = 0; start < Math.max(1, rows.length); start += size) {
    const details = rows.slice(start, start + size)
    const end = start + details.length
    const range = details.length ? `${start}..${end - 1}` : ''
    // 只在尾页声明遗漏，索引范围仍严格对应已显示的项目。
    if (omitted && end === rows.length) details.push(`[OMITTED ${omitted}]`)
    const message = `${label}[${range}] (total=${total}): ${details.join(' ') || '[EMPTY]'}`
    yield { module: 'application.launch', event, level: 'INFO', message }
  }
}

export function launchSnapshot(plan, env, requested) {
  const keys = environmentKeys(plan, requested)
  const projection = publicValues(plan.command, { env, keys }, maximum)
  return {
    isPrivate: projection.isPrivate,
    *events() {
      yield* pages(argumentSection, argumentsSnapshot(plan.command, projection), plan.command.length)
      yield* pages(environmentSection, environmentRows(keys, env, projection.isPrivate), keys.size)
    },
  }
}
