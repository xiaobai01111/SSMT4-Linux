import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { parseArguments } from './arguments.mjs'
import { dx12Backend, dx12BridgeSource, dx12Source, probeDx12Mount, validateDx12Entry, validateDx12Route, verifyDx12Adapter, verifyDx12Library } from './dx12-session.mjs'
import { LaunchError } from './environment.mjs'
import { gameFiles } from './execute.mjs'
import { verifyGraphicsLayer } from './graphics.mjs'
import { planMigoto } from './migoto.mjs'
import { checkDx11Files, migotoPaths } from './migoto-layout.mjs'
import { graphicsChoice, program, resolveProton } from './options.mjs'
import { managedReshade, originalBackend, originalCore, originalId, originalPackage, verifyOriginalPackage, verifyOriginalReshade } from './wwmi-dx12.mjs'
import { reshadeBase } from './reshade-addon.mjs'

const exec = promisify(execFile)
const graphics = ['dxvk', 'vkd3d']
// 显式查询只检查所选依赖；真实启动复用结论相同的检查，但不多挂载一次游戏视图。
const vulkanMessage = '未验证可用的 64 位 Vulkan 设备。'

async function probe(id, verify) {
  // 未完成的探测不算通过；保留具体失败原因，不以报告失败代替单项结果。
  try {
    const evidence = await verify()
    return { id, status: 'verified', detail: typeof evidence === 'string' ? evidence : undefined }
  } catch (error) {
    const missing = error instanceof LaunchError || ['ENOENT', 'EACCES', 'ENOTDIR'].includes(error.code)
    return { id, status: missing ? 'missing' : 'unknown', detail: error.message }
  }
}

async function verifyTarget({ config, target, migoto, lockedPrefix }, dx12) {
  if (migoto.targetError) throw new LaunchError(migoto.targetError)
  if (!target) throw new LaunchError('3DMigoto 需要已登记的 Windows 本体。')
  if (dx12) validateDx12Route(target)
  const files = await gameFiles(target, config, lockedPrefix)
  if (dx12) return validateDx12Entry(target, files, config.launch.migotoMode === 'zzmidx12', config.launch.migotoMode === originalId)
  // 借用实际 DX11 启动的入口判定；重检不需要开启开关，也不部署或修改目录。
  const checked = { ...config, launch: { ...config.launch, migotoEnabled: true } }
  const parsed = parseArguments(config.launch.args)
  await planMigoto(migoto, { config: checked, target, files, args: parsed.args.slice(parsed.marker + 1) })
}

function dx11Checks(request) {
  const { migoto } = request
  const files = kind => probe(kind, () => {
    const paths = migoto.taskId ? migotoPaths(migoto.dataDir, migoto.taskId) : undefined
    return checkDx11Files(paths, migoto, kind)
  })
  return [files('bridge'), files('libraries'), probe('namespace', async () => {
    // 走真实挂载命名空间，不用 bwrap 的版本信息替代权限证据。
    const bwrap = await program('bwrap')
    return exec(bwrap, ['--ro-bind', '/', '/', '--', '/usr/bin/true'], { timeout: 3500 })
  })]
}

function vulkanCheck(status) {
  // Rust 从宿主实际枚举设备；未见到成功证据不能推测另一 ABI 可用。
  return status === 'available' ? { id: 'vulkan64', status: 'verified' }
    : { id: 'vulkan64', status: status === 'unavailable' ? 'missing' : 'unknown', detail: vulkanMessage }
}

function graphicsCheck(kind, { root, runtime, proton }) {
  // 内置层以所选 Proton 为基准，独立组件必须可以替换同架构的实际文件。
  return proton.then(result => {
    if (runtime.dxvk.version === 'disabled' || runtime[kind].version === 'disabled' || (kind === 'vkd3d' && runtime.proton.disableD3d12)) {
      return { id: kind, status: 'missing', detail: 'DX12 3DMigoto 需要启用 DXVK、VKD3D 和 D3D12。' }
    }
    if (result.status !== 'verified') return { id: kind, status: 'unknown' }
    return probe(kind, async () => verifyGraphicsLayer(result.detail, kind, await graphicsChoice(root, kind, runtime)))
  })
}

function dx12Checks(root, request, proton) {
  const { config, migoto, target, lockedPrefix } = request
  const graphicsContext = { root, runtime: config.runtime, proton }
  // Bridge 一项只验证配置的文件可读；协议兼容性留给实际进程，不运行它来探测。
  return [vulkanCheck(migoto.vulkan64), ...graphics.map(kind => graphicsCheck(kind, graphicsContext)),
    probe('bridge', () => dx12BridgeSource(migoto)),
    ...(migoto.deploymentError ? [{ id: 'deployment', status: 'missing', detail: migoto.deploymentError }] : config.launch.migotoMode === originalId ? [
      // 报告项使用翻译语义键；启动档案仍保存发行包自己的 wwmi-dx12 标识。
      probe('wwmiDx12', () => verifyOriginalPackage(originalPackage(migoto))),
      probe('wwmi', async () => (await originalCore(migoto)).root),
      probe('reshade', async () => {
        const files = await gameFiles(target, config, lockedPrefix)
        const managed = managedReshade(migoto)
        const host = { executable: files.executable, prefix: lockedPrefix || config.launch.prefix || target?.prefix, gameDir: target?.gameDir }
        return verifyOriginalReshade(managed, host, managed ? undefined : reshadeBase(config.launch))
      }),
    ] : [probe('projectbunny', () => verifyDx12Library(dx12Source(migoto))),
      ...(config.launch.migotoMode === 'zzmidx12' ? [probe('zzmidx12', () => verifyDx12Adapter(migoto))] : [])]),
    probe('mount', () => probeDx12Mount())]
}

export async function verifyDx12Runtime({ files }, vulkan64) {
  if (vulkan64 !== 'available') throw new LaunchError(vulkanMessage)
  // 代理库的摘要和挂载在实际会话中验证，这里不重复读取 DLL 或建立探测挂载。
  await Promise.all(graphics.map(kind => verifyGraphicsLayer(files.proton, kind, files.graphics[kind])))
}

export async function checkMigoto(root, request) {
  const { config, migoto } = request
  const { runtime } = config
  if (runtime.mode !== 'proton') return { ready: false, checks: [{ id: 'runtime', status: 'missing' }] }
  const { migotoMode } = config.launch
  const dx12 = ['dx12', 'zzmidx12', originalId].includes(migotoMode)
  const backend = await probe('backend', () => {
    if (migotoMode === originalId) originalBackend(migoto)
    else if (dx12) dx12Backend(migoto)
    else if (migotoMode !== 'dx11') throw new LaunchError('已保存的游戏配置无效，请重新保存。')
    else if (!migoto?.importer) throw new LaunchError('此游戏没有已登记的 DX11 3DMigoto 导入器。')
  })
  const checks = [backend]
  // 未登记的后端不得触发另一个导入器的包检查，或尝试挂载文件。
  if (backend.status !== 'verified') return { ready: false, checks }
  const proton = probe('proton', () => resolveProton(root, runtime.proton))
  checks.push(...await Promise.all([probe('target', () => verifyTarget(request, dx12)), proton,
    ...(runtime.proton.pressureVessel ? [probe('umu', () => program('umu-run'))] : []),
    ...(dx12 ? dx12Checks(root, request, proton) : dx11Checks(request))]))
  return { checks, ready: checks.every(item => item.status === 'verified') }
}
