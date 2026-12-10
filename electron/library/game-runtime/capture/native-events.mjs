import { stripVTControlCharacters } from 'node:util'

const levels = { fatal: 'FATAL', critical: 'FATAL', error: 'ERROR', err: 'ERROR', warn: 'WARN', warning: 'WARN', info: 'INFO', notice: 'INFO', debug: 'DEBUG', fixme: 'DEBUG', trace: 'TRACE', log: 'TRACE', memdump: 'TRACE' }
const wineTargets = { loaddll: 'runtime.wine.dll', module: 'runtime.wine.dll', seh: 'runtime.wine.seh', unwind: 'runtime.wine.seh', thread: 'runtime.wine.thread', process: 'runtime.wine.process', reg: 'runtime.wine.registry', sync: 'runtime.wine.sync', heap: 'runtime.wine.memory', mmdevapi: 'runtime.wine.audio', dinput: 'runtime.wine.input', winsock: 'runtime.wine.network', mscoree: 'runtime.wine.mono', mshtml: 'runtime.wine.gecko', server: 'runtime.wine.server', debugstr: 'application.debugstr', wined3d: 'graphics.wined3d' }
// 只接受能辨别所属组件的标头；裸 `warn:` 不足以断言是 DXVK。
const dxvkInit = /^info:\s+D3D11InternalCreateDevice: Using feature level \d{1,2}_\d$/i
// 着色器阶段和完整哈希是现有 DXVK 编译行的特征，不能只凭 debug 等级归类。
const dxvkShader = /^debug:\s+Compiling shader (?:cs|fs|vs)\.[a-f\d]{32}$/i
// 只在明确的组件初始化行打标；版本、构建标记及失败行不是初始化结果。
const vkd3dInit = /^(?:vkd3d_instance_init|d3d12_device_(?:init|caps_init_\w+))$/i
const backtrace = /^\s*Backtrace:\s*$/i
const protonLevel = /^Proton:\s*(Error|Warning):/i
const wineCrash = /^wine: Unhandled (?:page fault|exception)\b/i
const invisible = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/gu
const prefixes = [
  [/^Proton:/i, 'runtime.proton'], [/^(?:umu-launcher|umu-run|pressure-vessel)(?:\[|:|\s)/i, 'runtime.container'],
  [/^(?:\w+:\s*)?DXVK[- ]NVAPI\b/i, 'graphics.dxvk.nvapi'], [/^(?:\w+:\s*)?DXVK\b/i, 'graphics.dxvk'],
  [/^(?:\w+:\s*)?Dxvk(?:Instance|Device)(?:::|:)/i, 'graphics.dxvk'], [dxvkInit, 'graphics.dxvk'], [dxvkShader, 'graphics.dxvk'],
  [/^(?:(?:\d+\.\d+|[0-9a-f]+):)*(?:err|warn|fixme|info|trace):vkd3d(?:_|:)/i, 'graphics.vkd3d'],
  [/^(?:\[Vulkan Loader\]|(?:ERROR|WARNING|INFO|DEBUG)\s*\|\s*(?:DRIVER|LAYER|LOADER))/, 'graphics.vulkan.loader'],
  [/^(?:Validation (?:Error|Warning)|(?:ERROR|WARNING).*\bVUID-)/, 'graphics.vulkan.validation'],
  [/^\[gamescope\]|^gamescope:/i, 'graphics.gamescope'], [/^\[MANGOHUD\]/i, 'graphics.mangohud'],
]

// 普通 Wine 的频道头与 VKD3D 的函数头不同；两者都不从 DLL 路径猜组件。
function wineApi(text) {
  const api = /^(?:\d+\.\d+:)?(?:([a-f\d]{1,8}):)?([a-f\d]{1,8}):(err|error|warn|fixme|trace|info):(vkd3d-proton|vkd3d_\w+|d3d12_\w+|nvapi(?:64)?|nvofapi64):(?:(vkd3d_\w+|d3d12_\w+):)?/i.exec(text)
  if (!api) return
  // 函数名和正文用于识别图形证据，不直接转成结构化字段。
  return [...windowsFields(api, /^nv/i.test(api[4]) ? 'graphics.dxvk.nvapi' : 'graphics.vkd3d'),
    text.slice(api[0].length).trimStart(), api[5] ?? api[4]]
}

function wineHeader(text, origin) {
  const api = wineApi(text)
  if (api) return api
  if (origin === 'graphics.vkd3d') return [origin, /^(?:[a-f\d]+:)?(err|info|trace|fixme|warn):/i.exec(text)?.[1], null, {}]
  const wine = /^(?:\d+\.\d+:)?(?:([a-f\d]{1,8}):)?([a-f\d]{1,8}):(err|warn|fixme|trace):([a-z0-9_]+):/i.exec(text)
  if (!wine || wine[4].startsWith('vkd3d')) return
  return windowsFields(wine, Object.hasOwn(wineTargets, wine[4]) ? wineTargets[wine[4]] : 'runtime.wine')
}

function windowsFields(match, target) {
  // Wine 的十六进制线程号属于 Windows 命名空间，不能充当 Linux TID。
  const fields = { wineThreadId: match[2] }
  if (match[1]) fields.wineProcessId = match[1]
  const name = match[4].toLowerCase()
  const channel = Object.hasOwn(wineTargets, name) || /^(?:vkd3d-proton|nvapi(?:64)?|nvofapi64)$/.test(name) ? name : undefined
  return [target, match[3], channel, fields]
}

function identify(text, origin) {
  if (backtrace.test(text)) return ['runtime.wine.seh', null, null, {}]
  const windows = wineHeader(text, origin)
  if (windows) return windows
  const gst = /^\d+:\d\d:\d\d\.\d+\s+(\d{1,10})\s+0x[\da-f]+\s+(ERROR|WARN(?:ING)?|FIXME|INFO|DEBUG|LOG|TRACE|MEMDUMP)\s+[\w-]+/i.exec(text)
  if (gst) return ['runtime.gstreamer', gst[2], null, { emittingPid: Number(gst[1]) }]
  return plainHeader(text, origin)
}

function plainHeader(text, origin) {
  // Proton 重定向文件混有任意子进程输出。路径是传输来源，不等于发言组件。
  const target = prefixes.find(([pattern]) => pattern.test(text))?.[1] ?? (origin === 'runtime.proton' ? 'application.native' : origin)
  if (target === 'runtime.proton') return [target, protonLevel.exec(text)?.[1], null, {}]
  const severity = /^(?:\[Vulkan Loader\]\s*|Validation\s+)?(?:[a-f\d.]+:)*(fatal|critical|err(?:or)?|warn(?:ing)?|fixme|debug|trace|info)\s*(?=[:|\s])/i.exec(text)?.[1]
  return [target, severity, null, {}]
}

export function cleanDiagnosticText(text) {
  return stripVTControlCharacters(text).replace(invisible, '')
}

// 识别来自正文的证据，不凭 stderr、非零退出或 SIGKILL 推导原因。
export function nativeEvent(text, origin) {
  const message = cleanDiagnosticText(text)
  // 只在识别格式时忽略首尾空白，显示正文保留原缩进。
  const raw = message.trim()
  if (!raw) return null
  const header = identify(raw, origin)
  const [module, nativeLevel, channel, fields] = header
  fields.stream = origin
  const record = { module, event: 'output',
    level: levels[nativeLevel?.toLowerCase()] ?? 'UNKNOWN', nativeLevel: nativeLevel ?? undefined, channel: channel ?? undefined,
    message, fields }
  if (backtrace.test(raw)) record.event = 'stack_reported'
  else if (!reportedFault(raw, record)) addGraphicsEvidence(raw, record, header)
  return record
}

function addGraphicsEvidence(raw, { module, level, fields }, [, , , , body, nativeFunction]) {
  const vkd3d = module === 'graphics.vkd3d' && reportedVkd3d(body)
  const evidence = reportedVersions(raw) || vkd3d
  if (evidence) Object.assign(fields, evidence)
  if (dxvkInit.test(raw) || (module === 'graphics.vkd3d' && level === 'INFO' && !vkd3d && vkd3dInit.test(nativeFunction))) {
    fields.initializationObserved = true
  }
}

function reportedVkd3d(body) {
  if (!body) return
  const version = /^vkd3d-proton - applicationVersion: (\d{1,6}\.\d{1,6}\.\d{1,6})\.$/i.exec(body)
  if (version) return { reportedComponent: 'VKD3D-Proton', reportedVersion: version[1] }
  const build = /^vkd3d-proton - build: ([\da-f]{15,16}\+?)\.$/i.exec(body)
  if (build) return { reportedBuild: build[1] }
}

function reportedVersions(raw) {
  // DLL 路径和用户选项不能作为已加载版本的证据，只保留组件主动输出的标头。
  const version = /^(?:info:\s*)?(DXVK(?:[- ]NVAPI)?|Wine)[: -]+v?(\d{1,6}(?:\.\d{1,6}){1,3}(?:[-+](?:\d{1,6}(?:-g[a-f\d]{7,40})?|g[a-f\d]{7,40}|(?:rc|alpha|beta)[.-]?\d{1,4}))?)$/i.exec(raw)
  if (version) return { reportedComponent: version[1], reportedVersion: version[2] }
  const driver = /^(?:info:\s*)?Driver\s*:\s*((?:NVIDIA|AMD|Intel|RADV|Mesa|anv)(?: v?\d{1,6}(?:\.\d{1,6}){1,3})?)$/i.exec(raw)
  if (driver) return { reportedDriver: driver[1] }
  const adapter = /^info:\s*(NVIDIA|AMD|Intel)\b[\w .()-]{0,100}:$/i.exec(raw)
  if (adapter) return { reportedAdapter: adapter[1] }
}

function reportedFault(raw, record) {
  if (deviceLost(raw, record.level)) {
    // 报告 API 返回码不等于应用崩溃，保留原始等级及实际来源。
    Object.assign(record, { module: 'graphics.gpu.device', event: 'device_lost_reported', code: 'VK_ERROR_DEVICE_LOST', level: 'ERROR' })
    return true
  }
  if (!wineCrash.test(raw)) return false
  Object.assign(record, { module: 'application.crash', event: 'runtime_crash', code: 'WINE_UNHANDLED_EXCEPTION', level: 'ERROR' })
  return true
}

function deviceLost(raw, level) {
  if (!/\bVK_ERROR_DEVICE_LOST\b/.test(raw)) return false
  return level === 'ERROR' || raw.trim() === 'VK_ERROR_DEVICE_LOST'
    || /(?:failed|returned|result|reason|error)\s*[:=(]?\s*VK_ERROR_DEVICE_LOST\b/i.test(raw)
}
