import { constants } from 'node:fs'
import { open } from 'node:fs/promises'
import { join } from 'node:path'
import { isFile } from '../options.mjs'
import { isProtonBuild } from './proton-header.mjs'

const channels = { dll: 'loaddll', seh: 'seh', thread: 'thread', process: 'process', registry: 'reg', sync: 'sync', memory: 'heap', audio: 'mmdevapi', input: 'dinput', network: 'winsock', mono: 'mscoree', gecko: 'mshtml' }
const dxvk = { OFF: 'none', ERROR: 'error', WARN: 'warn', INFO: 'info', DEBUG: 'debug' }
const vkd3d = { OFF: 'none', ERROR: 'err', WARN: 'warn', INFO: 'info', DEBUG: 'fixme' }
const gst = { OFF: '0', ERROR: '1', WARN: '2', INFO: '4', DEBUG: '5' }
const loader = { OFF: undefined, ERROR: 'error', WARN: 'error,warn', INFO: undefined, DEBUG: 'error,warn,info' }

const warns = new Set(['WARN', 'INFO', 'DEBUG', 'TRACE'])

// 版本文件和脚本只作能力判断；限制读取长度，不执行不明程序来探测版本。
async function prefix(path, length) {
  let file
  try {
    file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK)
    if (!(await file.stat()).isFile()) return ''
    const bytes = Buffer.allocUnsafe(length)
    const { bytesRead } = await file.read(bytes, 0, length, 0)
    return bytes.toString('utf8', 0, bytesRead)
  } catch { return '' } finally { await file?.close().catch(() => {}) }
}

function wine(settings) {
  const root = settings['runtime.wine']
  const flags = ['-all']
  if (root !== 'OFF') flags.push('err+all')
  if (warns.has(root)) flags.push('warn+all')
  for (const entry of Object.entries(channels)) applyWineChannel(settings, entry, flags)
  return flags.join(',')
}

function applyWineChannel(settings, [target, channel], flags) {
  const level = settings['runtime.wine.' + target] ?? settings['runtime.wine']
  // 频道没有覆盖时沿用根规则，避免自动设置改变 Wine 其他模块的输出。
  if (level !== settings['runtime.wine']) {
    flags.push(`err${level === 'OFF' ? '-' : '+'}${channel}`)
    flags.push(`warn${warns.has(level) ? '+' : '-'}${channel}`)
  }
  if (['DEBUG', 'TRACE'].includes(level)) flags.push(`fixme+${channel}`)
}

function mapped(settings, key, table) {
  // 长期设置不会自动打开昂贵的第三方 TRACE；用户显式环境仍优先。
  const level = settings[key]
  return table[level === 'TRACE' ? 'DEBUG' : level]
}

async function hostLibrary(name) {
  // 这里只判断宿主 ABI 是否可见，不能据此断言游戏容器加载了库。
  const arch = { x64: 'x86_64', arm64: 'aarch64', ia32: 'i386' }[process.arch]
  for (const dir of ['/usr/lib', '/usr/lib64', `/usr/lib/${arch}-linux-gnu`]) {
    if (await isFile(join(dir, name))) return true
  }
  return false
}

function environment(plan, settings) {
  const env = { ...plan.env }, fields = { requested: [] }, { config } = plan
  const custom = new Set(config.launch.env.map(row => row.key))
  // 游戏设置及已有显式环境优先。记录变量名而非值，不触及桌面或其他游戏。
  function set(key, value, replace = false) {
    if (value === undefined || custom.has(key) || (!replace && env[key] !== undefined)) return
    env[key] = value; fields.requested.push(key)
  }
  return { env, fields, set, settings }
}

function nvapiLevel(settings) {
  const level = settings['graphics.dxvk.nvapi']
  // NVAPI 只区分 info、trace 和关闭；并不存在原生 warn 等级。
  return ['TRACE', 'DEBUG'].includes(level) ? 'info' : 'none'
}

function configureDxvk({ env, settings, set }) {
  set('DXVK_LOG_LEVEL', mapped(settings, 'graphics.dxvk', dxvk))
  // 1.10 默认额外写游戏目录，2.7 则按 Wine 控制台决定；两者均支持 none。
  set('DXVK_LOG_PATH', 'none')
  if (env.PROTON_ENABLE_NVAPI === '1') set('DXVK_NVAPI_LOG_LEVEL', nvapiLevel(settings))
}

function configureVkd3d(plan, { env, settings, set }) {
  if (plan.config.runtime.proton.disableD3d12 || plan.config.runtime.vkd3d.version === 'disabled') return
  // 只替换启动器写入的 none，不替换继承或手动设置的变量。
  const replace = plan.envProvenance?.defaultVkd3dDebug && env.VKD3D_DEBUG === 'none'
  set('VKD3D_DEBUG', mapped(settings, 'graphics.vkd3d', vkd3d), replace)
}

async function configureProton(plan, session) {
  const { files, config } = plan
  const { fields, settings, set } = session
  const script = await prefix(join(files.proton, 'proton'), 384 * 1024)
  const version = (await prefix(join(files.proton, 'version'), 128)).split('\n', 1)[0].trim()
  if (isProtonBuild(version)) fields.protonBuild = version
  // 不使用 default/experimental 等偏好充当版本号。
  if (script.includes('WINEDEBUG')) set('WINEDEBUG', wine(settings))
  if (config.runtime.dxvk.version === 'disabled') return
  configureDxvk(session)
  configureVkd3d(plan, session)
}

async function configureVulkan({ settings, set }) {
  if (!await hostLibrary('libvulkan.so.1')) return
  set('VK_LOADER_DEBUG', mapped(settings, 'graphics.vulkan.loader', loader))
}

export async function nativeSettings(plan, settings) {
  const session = environment(plan, settings)
  if (plan.proton) await configureProton(plan, session)
  await configureVulkan(session)
  // 不默认改变 GStreamer 的输出量；专项配置或显式关闭才写入原生设置。
  if (['DEBUG', 'TRACE', 'OFF', 'WARN', 'ERROR'].includes(settings['runtime.gstreamer']) && await hostLibrary('libgstreamer-1.0.so.0')) {
    session.set('GST_DEBUG', mapped(settings, 'runtime.gstreamer', gst)); session.set('GST_DEBUG_NO_COLOR', '1')
  }
  return { env: session.env, fields: session.fields }
}
