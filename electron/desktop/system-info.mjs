import { bindOperation, observeOperation } from '../shared/business-ipc.mjs'
import { existsSync } from 'node:fs'
import { cpus, machine, release, totalmem } from 'node:os'
import { executeNative as execute, parseNativeReply } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { supplementDependencies } from './dependency-evidence.mjs'

const selectors = ['DRI_PRIME', 'MESA_VK_DEVICE_SELECT', '__NV_PRIME_RENDER_OFFLOAD', '__NV_PRIME_RENDER_OFFLOAD_PROVIDER', '__VK_LAYER_NV_optimus', 'DXVK_FILTER_DEVICE_NAME', 'VKD3D_FILTER_DEVICE_NAME']
// 原生助手只检测宿主依赖；Electron 由当前正在处理 IPC 的主进程确认。
const dependencies = ['libarchive', 'vulkan', 'bsdtar', 'getent', 'umu', 'systemdRun', 'systemctl', 'systemdUser',
  'cgroup', 'bwrap', 'gamemode', 'mangohud', 'gamescope', 'cp']
const dependencyStatuses = ['available', 'unavailable', 'unknown']

async function inspectDependencies(root, id) {
  const { stdout } = await execute(helperPath(root), ['ui-system-dependencies'], { timeout: 8000, killSignal: 'SIGKILL', maxBuffer: 4096 }, id)
  const value = parseNativeReply(stdout)
  // 协议不完整时不能把遗漏的项当成缺失，也不能混用不同版本的快照。
  if (!value || Object.keys(value).length !== dependencies.length
    || !dependencies.every(key => Object.hasOwn(value, key) && dependencyStatuses.includes(value[key]))) {
    throw new Error('系统依赖探测回执无效')
  }
  // 软件包索引不可读不应抹去原生助手已验证的库或会话。
  const snapshot = await supplementDependencies(value).catch(() => value)
  return { ...snapshot, electron: 'available' }
}

function dependencyProbe(contents, root) {
  return observeOperation(contents, {
    module: 'system_info', event: 'ui-system-dependencies', code: 'SYSTEM_PROBE', polling: true,
    run: id => inspectDependencies(root, id),
    // 助手故障不表示本机缺少依赖；已知的 Electron 状态仍可供页面使用。
    onFailure: () => ({ ...Object.fromEntries(dependencies.map(key => [key, 'unknown'])), electron: 'available' }),
  })
}

function probeReply(action, stdout) {
  const value = parseNativeReply(stdout)
  if (action === 'ui-system-info' && !Array.isArray(value?.gpus)) throw new Error('系统探测回执缺少 GPU 列表')
  if (action === 'ui-opengl' && value !== null && typeof value?.renderer !== 'string') throw new Error('OpenGL 回执缺少渲染器')
  return value
}

function nativeProbe({ contents, helper }, action, timeout) {
  return observeOperation(contents, {
    module: 'system_info', event: action, code: 'SYSTEM_PROBE', polling: true,
    failure: action === 'ui-opengl' ? 'OpenGL 探测失败。' : '原生系统探测失败。',
    run: async id => {
      // 只启动应用自带的助手。驱动在独立进程调用库，卡住时不会阻塞主窗口。
      const { stdout } = await execute(helper, [action], { timeout, killSignal: 'SIGKILL', maxBuffer: 512 * 1024 }, id)
      return { value: probeReply(action, stdout) }
    },
    // 单独探测失败不能抹去其他结果；编号随缺失的结果一起返回。
    onFailure: failure => ({ failure }),
  })
}

async function inspect(contents, root) {
  const helper = helperPath(root)
  const [graphics, openGL] = await Promise.all([
    nativeProbe({ contents, helper }, 'ui-system-info', 15000),
    nativeProbe({ contents, helper }, 'ui-opengl', 5000),
  ])
  // 这些是启动环境里的覆盖项，不将第一张 PCI/Vulkan 设备误认为所有游戏选中的 GPU。
  const selection = selectors.filter(key => process.env[key]).map(key => `${key}=${process.env[key]}`)
  const packaging = existsSync('/.flatpak-info') ? 'Flatpak' : process.env.SNAP ? 'Snap' : null
  const { value: native = null, failure: nativeFailure } = graphics
  const { value: gl = null, failure: glFailure } = openGL
  const probeErrors = nativeFailure || glFailure ? { native: nativeFailure, gl: glFailure } : undefined
  return { native, gl, cpu: cpus()[0]?.model ?? null, memory: totalmem(), arch: machine(), kernel: release(), selection, packaging,
    ...(probeErrors && { probeErrors }) }
}

export function bindSystemInfo(contents, page, root) {
  let pending, pendingDependencies
  // 同一窗口共享在途探测和诊断；完成后再次访问可检测热插拔设备。
  bindOperation(contents, { page, channel: 'ssmt4:system-info' }, (_event, ...args) => {
    if (args.length) return null
    return {
      module: 'system_info', event: 'inspect', code: 'SYSTEM_PROBE', polling: true,
      run: () => pending ??= inspect(contents, root).finally(() => { pending = undefined }),
    }
  })
  bindOperation(contents, { page, channel: 'ssmt4:system-dependencies' }, (_event, ...args) => {
    if (args.length) return null
    return {
      module: 'system_info', event: 'dependencies', code: 'SYSTEM_PROBE', polling: true,
      run: () => pendingDependencies ??= dependencyProbe(contents, root).finally(() => { pendingDependencies = undefined }),
    }
  })
}
