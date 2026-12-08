import { diagnostics } from './capture/diagnostics.mjs'
import { processStatus } from './process-status.mjs'
import { spawn } from 'node:child_process'
import { constants } from 'node:fs'
import { lstat, mkdir, realpath, rm, symlink } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join } from 'node:path'
import { gameArguments } from './arguments.mjs'
import { dx12AdapterSource, dx12Environment, dx12Source, planDx12Bridge, runDx12Scope, validateDx12Entry, validateDx12Route } from './dx12-session.mjs'
import { LaunchError, launchEnvironment } from './environment.mjs'
import { bundledGraphicsPath, stageGraphics } from './graphics.mjs'
import { launchWithMigotoCompiler, planMigoto, prepareMigoto, windowsPath } from './migoto.mjs'
import { configFile, directory, dx11Resolution, isFile, prepareProton, program } from './options.mjs'
import { checkPrefixLauncherOptions, prefixLauncherEntry } from './prefix-launcher.mjs'
import { payloadFailure, runScope, withoutOwner } from './scope.mjs'
import { managedReshade, managedWwmiClient, originalCore, originalId, originalPackage, verifyOriginalReshade } from './wwmi-dx12.mjs'
import { reshadeBase } from './reshade-addon.mjs'

const gameFailure = status => '游戏启动命令非正常退出（' + status + '）。'
const protonVerb = 'waitforexitandrun'

async function gameEntry(target, config, lockedPrefix) {
  const { launch, runtime } = config
  if (target?.prefixLauncher !== undefined && target.prefixLauncher !== null) {
    return prefixLauncherEntry(target, config, lockedPrefix || launch.prefix || target.prefix)
  }
  // 普通安装保留已保存的自定义主程序优先级。
  const input = launch.executable || (target ? join(target.gameDir, target.entry) : '')
  const invalid = '请安装游戏或指定有效的主程序。'
  if (!isAbsolute(input) || !await isFile(input, runtime.mode === 'native' ? constants.X_OK : constants.R_OK)) throw new LaunchError(invalid)
  return realpath(input)
}

async function installedPrefixEntry(prefix, entry) {
  const unavailable = '受管 Wine Prefix 内的游戏入口不可用。'
  if (!prefix || !isAbsolute(prefix) || !/\.exe$/i.test(entry)) throw new LaunchError(unavailable)
  const path = `${prefix}/drive_c/${entry}`
  // 比较原始路径，禁止规范化后接受上级分量，或通过链接改选另一个入口。
  if (await realpath(path).catch(() => '') !== path || !await isFile(path)) throw new LaunchError(unavailable)
  return path
}

export async function gameFiles(target, config, lockedPrefix) {
  const entryInPrefix = target?.entry?.startsWith('C:/') === true
  const executable = entryInPrefix ? await installedPrefixEntry(target.prefix, target.entry.slice(3)) : await gameEntry(target, config, lockedPrefix)
  const cwd = await directory(config.launch.cwd || dirname(executable), '游戏工作目录不可用。')
  return { executable, cwd, entryInPrefix }
}

async function runProcess(command, { cwd, env }, capture) {
  // 游戏和脚本的原始输出不进入配置 IPC，避免进程输出被解析成业务回执。
  let child
  try {
    child = spawn(command[0], command.slice(1), { cwd, env, stdio: withoutOwner(['ignore', capture ? 'pipe' : 'ignore', 'pipe']) })
    let category
    const status = await processStatus(child, capture, reason => { category = reason })
    return { status, category }
  } catch (cause) {
    if (!child) await capture?.finish().catch(() => {})
    // 检查与启动之间程序或工作目录可能被删除；仅向界面返回可操作的诊断。
    throw new LaunchError('启动本机进程失败，请检查路径和执行权限。', { cause })
  }
}

function phaseError(message, category) {
  return Object.assign(new LaunchError(message), { category })
}

function runtimeEntry({ umu }, path) {
  return umu ? [umu] : [join(path, 'proton'), protonVerb]
}

async function prepareDirectPrefix(prefix, entryInPrefix) {
  // UMU 的 Wine 根与兼容数据目录相同；直启只补链接，不搬动目录或覆盖现有链接。
  const path = join(prefix, 'pfx')
  const entry = await lstat(path).catch(error => { if (error.code !== 'ENOENT') throw error })
  if (!entry) return symlink('.', path)
  if (!entryInPrefix && entry.isDirectory()) return
  if (entry.isSymbolicLink() && await realpath(path).catch(() => '') === prefix) return
  throw new LaunchError(entryInPrefix ? 'Proton 直启的 pfx 必须指向安装时的受管 Wine Prefix。'
    : 'Proton 直启的 pfx 必须是目录或指向当前 Wine Prefix。')
}

async function updateRegistry({ proton, command, runtimeIndex, bridge }, context, target) {
  const entry = runtimeEntry(proton, context.env.PROTONPATH)
  if (!proton.umu) {
    await prepareDirectPrefix(context.prefix, context.entryInPrefix)
    // 注册表和游戏都用同一份 Proton，包含本次选中的 DXVK 等覆盖。
    command[runtimeIndex] = entry[0]
  }
  // 即使官方启动器是 Proton 入口，Windows 版本仍按实际游戏进程配置。
  const exe = basename(bridge?.publisherBody ?? (!context.entryInPrefix && target?.prefixLauncher ? target.entry : context.executable))
  const appKey = 'HKCU\\Software\\Wine\\AppDefaults\\' + exe
  // 禁用本次注册表辅助进程的 Proton 日志，避免覆盖最后一次游戏日志。
  const env = { ...context.env, PROTON_LOG: '0' }
  const run = args => runProcess([...entry, 'C:\\windows\\system32\\reg.exe', ...args], { ...context, env })
  // 先应用用户注册表文件，再写应用级 Windows 版本，避免同一个键出现两个来源。
  if (proton.registry) {
    const { status, category } = await run(['import', windowsPath(proton.registry)])
    if (status !== 0) throw phaseError('导入游戏注册表文件失败（' + status + '）。', category)
  }
  const { status, category } = await run(['add', appKey, '/v', 'Version', '/t', 'REG_SZ', '/d', 'win' + proton.windows, '/f'])
  if (status !== 0) throw phaseError('无法设置游戏的 Windows 版本（' + status + '）。', category)
}

async function componentPath(kind, config, files) {
  if (!files.proton || config.runtime.dxvk.version === 'disabled' || config.runtime[kind].version === 'disabled') return
  if (kind === 'vkd3d' && config.runtime.proton.disableD3d12) return
  // 普通启动无需探测内置 DLL 目录，只有模板引用占位符时才查找。
  const token = '$' + '{' + kind.toUpperCase() + '_DIR}'
  if (config.launch.args.includes(token)) return files.graphics[kind]?.path ?? bundledGraphicsPath(files.proton, kind)
}

function d3d12Enabled({ mode, proton, dxvk, vkd3d }) {
  return mode === 'proton' && !proton.disableD3d12 && dxvk.version !== 'disabled' && vkd3d.version !== 'disabled'
}

function dx12Resources(snapshot, mode) {
  if (mode === originalId) return { original: { pkg: originalPackage(snapshot), reshade: managedReshade(snapshot) } }
  return { library: dx12Source(snapshot), adapter: mode === 'zzmidx12' ? dx12AdapterSource(snapshot) : undefined }
}

function migotoDx12(snapshot, config, target) {
  if (!snapshot || !config.launch.migotoEnabled) return
  // 活动快照代表全局开关已开启；原生模式也不能绕过所选的 Windows 导入器。
  if (config.runtime.mode !== 'proton') throw new LaunchError('3DMigoto 需要 Proton；请切回 Proton 或关闭模组后再启动。')
  const { migotoMode } = config.launch
  if (migotoMode === 'dx11') return
  if (!['dx12', 'zzmidx12', originalId].includes(migotoMode)) throw new LaunchError('已保存的游戏配置无效，请重新保存。')
  validateDx12Route(target)
  if (snapshot.deploymentError) throw new LaunchError(snapshot.deploymentError)
  if (!d3d12Enabled(config.runtime)) {
    throw new LaunchError('DX12 3DMigoto 需要启用 DXVK、VKD3D 和 D3D12。')
  }
  return dx12Resources(snapshot, migotoMode)
}

async function argv(config, files, gameDir) {
  const [dxvk, vkd3d] = await Promise.all(['dxvk', 'vkd3d'].map(kind => componentPath(kind, config, files)))
  const parsed = gameArguments(config.launch.args, {
    GAME_DIR: gameDir, PREFIX: files.prefix, PROTON_DIR: files.proton,
    DXVK_DIR: dxvk, VKD3D_DIR: vkd3d,
  })
  if (d3d12Enabled(config.runtime) && config.runtime.vkd3d.forceDx12 && !parsed.args.includes('-dx12')) parsed.args.push('-dx12')
  return parsed
}

async function argumentWrapper([name, ...args]) {
  if (name === undefined) return []
  const message = '启动参数中的包装程序不可执行。'
  if (!name) throw new LaunchError(message)
  const path = /^[\w.+-]+$/.test(name) ? await program(name) : await configFile(name, message, constants.X_OK)
  return [path, ...args]
}

async function windowsEntry(target, proton) {
  if (!target?.launcher) return
  if (!proton) throw new LaunchError('此启动前置需要 Proton 运行环境。')
  const launcher = join(target.gameDir, target.launcher)
  if (!await isFile(launcher, constants.R_OK)) throw new LaunchError('缺少启动前置，请检查游戏设置中的风控处理。')
  return launcher
}

function appendWindowsCommand(command, { files, windowsLauncher, args, bridge }) {
  // Bridge 自己启动已登记的游戏，启动器不再把游戏入口拼到兼容层命令后。
  if (bridge) {
    command.push(...bridge.argv)
    return
  }
  if (windowsLauncher) command.push(windowsLauncher)
  command.push(windowsLauncher ? windowsPath(files.executable) : files.executable, ...args)
}

async function commandPlan({ files, proton, windowsLauncher, args, wrap, bridge }) {
  const command = await argumentWrapper(wrap)
  const commandRole = proton || command.length ? 'launcherOrWrapper' : 'application'
  let runtimeIndex
  if (proton) {
    command.push(...proton.wrapperCommands)
    runtimeIndex = command.length
    command.push(...runtimeEntry(proton, files.proton))
  }
  // 记下兼容层入口后的原始参数边界，供受管 Proton 日志在内存中逐项对照。
  const windowsStart = command.length
  appendWindowsCommand(command, { files, windowsLauncher, args, bridge })
  return { command, commandRole, runtimeIndex, windowsArgv: proton ? command.slice(windowsStart) : undefined }
}

async function prepareOriginal(original, { config, target, files, migoto }) {
  const { reshade } = original
  if (!reshade) original.baseOverride = reshadeBase(config.launch)
  // 原版的 WWMI 核心和 ReShade 是独立证据；缺任一项都不能形成可运行的 Bridge 配置。
  const [core] = await Promise.all([originalCore(migoto), verifyOriginalReshade(reshade, { ...files, gameDir: target.gameDir }, original.baseOverride)])
  original.core = core
}

async function planWindowsPayload(input) {
  if (input.dx12) return planDx12Payload(input)
  const { config, target, files, migoto, args } = input
  return { bridge: await planMigoto(migoto, { config, target, files, args }) }
}

async function planDx12Payload(input) {
  const { target, files, migoto, dx12, args } = input
  // DX12 只将已登记的游戏交给 Bridge；不把缺少的导入器替换成 XXMI 或普通启动。
  const entry = await validateDx12Entry(target, files, Boolean(dx12.adapter), Boolean(dx12.original))
  if (dx12.original) await prepareOriginal(dx12.original, input)
  return { dx12: { ...dx12, ...entry, dataDir: migoto.dataDir, taskId: migoto.taskId },
    bridge: await planDx12Bridge(migoto, { files, args, original: dx12.original }) }
}

export async function planGame(root, request) {
  const { config, target, lockedPrefix, migoto } = request
  const native = config.runtime.mode === 'native'
  const dependencies = migotoDx12(migoto, config, target)
  const files = await gameFiles(target, config, lockedPrefix)
  // 启动会沿用 Rust 已持锁的规范路径，预览才按草稿重新计算目录。
  const prefixPath = files.entryInPrefix ? target.prefix : lockedPrefix || config.launch.prefix || target?.prefix || ''
  if (files.entryInPrefix && (native || (lockedPrefix && lockedPrefix !== prefixPath))) {
    throw new LaunchError('此主程序需要使用安装时的受管 Wine Prefix 和 Proton。')
  }
  const proton = native ? null : await prepareProton(root, config, { files, prefixPath })
  const sidecar = !files.entryInPrefix && target?.prefixLauncher
  const parsed = await argv(config, files, sidecar ? target.gameDir : files.cwd)
  if (sidecar) checkPrefixLauncherOptions(target, parsed.args)
  const { dx12, bridge } = await planWindowsPayload({ config, target, files, migoto, dx12: dependencies, args: parsed.args })
  const windowsLauncher = bridge ? undefined : await windowsEntry(target, proton)
  const invocation = await commandPlan({ files, proton, windowsLauncher, bridge, ...parsed })
  return { config, files, proton, bridge, dx12, ...invocation, ...launchEnvironment(request, files) }
}

async function runScript(path, options, label) {
  if (!path) return
  const { status, category } = await runProcess([path], options)
  if (status !== 0) throw phaseError(label + ' (' + status + ')', category)
}

function payloadLaunchError(bridge, status) {
  if (bridge?.publisherBody) {
    return new LaunchError(`3DMigoto Bridge 官方启动链失败（${status}）。请查看 Bridge 日志，并确认部署的是支持官方启动器的新版 Bridge。`)
  }
  // 无法区分是 Bridge 拒绝配置还是游戏退出非零，必须保留兼容层交付的实际状态。
  if (bridge?.config.schemaVersion === 2) {
    return new LaunchError(`DX12 3DMigoto Bridge 或游戏退出失败（${status}）。请检查日志及 Bridge 版本是否支持 DX12 配置。`)
  }
  return new LaunchError(bridge ? `3DMigoto Bridge 启动失败（${status}）。请检查日志，并确认已重新部署支持 DX11 配置 v3 的 Bridge。` : gameFailure(status))
}

function shareDx12Paths(env, { dx12, bridge }, managed) {
  // UMU 默认从入口推断外接游戏盘；Bridge 在临时目录，仍须共享原游戏目录。
  env.STEAM_COMPAT_INSTALL_PATH = managed ? managedWwmiClient(dx12.body) : dx12.body
  const core = dx12.original?.core
  const visible = core ? [bridge.root, core.root, core.mods, core.shaders] : [bridge.directory]
  env.PRESSURE_VESSEL_FILESYSTEMS_RO = [env.PRESSURE_VESSEL_FILESYSTEMS_RO, ...visible].filter(Boolean).join(':')
  if (managed) env.PRESSURE_VESSEL_FILESYSTEMS_RW = [env.PRESSURE_VESSEL_FILESYSTEMS_RW, join(bridge.root, 'reshade')].filter(Boolean).join(':')
}

async function payloadCommand(plan) {
  if (!plan.dx12) return launchWithMigotoCompiler(plan)
  // 旧清单保留手动宿主策略；托管原版仅选择会话代理，不改变 D3D12 的加载规则。
  const original = plan.dx12.original
  const managed = Boolean(original?.reshade)
  const env = original && !managed ? { ...plan.env } : dx12Environment(plan.env, managed)
  if (managed) env.RESHADE_BASE_PATH_OVERRIDE = windowsPath(join(plan.bridge.root, 'reshade'))
  if (plan.proton.umu) shareDx12Paths(env, plan, managed)
  return { ...plan, env }
}

export async function runPayload(plan, { settings, target, pre }, report) {
  const { files, proton, bridge } = plan
  const context = { ...files, env: plan.env }
  report.stage = 'pre_script'
  await runScript(pre, context, '游戏启动前脚本失败。')
  if (bridge && !plan.dx12) {
    report.stage = 'preparation'
    await prepareMigoto(bridge, files, dx11Resolution(plan.config.runtime, plan.config.launch))
  }
  // 原生模式不需要在专用会话内执行 Wine 注册表命令。
  report.stage = 'registry'
  if (proton) await updateRegistry(plan, context, target)
  report.stage = 'spawn'
  // 注册表及前后脚本不继承游戏的 DLL 选择。
  const launch = await payloadCommand(plan)
  // 诊断只看到入组后实际执行的命令，PID 可能对应最外层包装器。
  const capture = settings ? await diagnostics(launch, settings, target, undefined, true).catch(() => {
    report.captureUnavailable = true
  }) : undefined
  report.capture = capture
  // 兼容层出口只报告进程结果；父层继续等待已有的游戏 cgroup 清空。
  const { status } = await runProcess(launch.command, { ...context, env: capture?.env ?? launch.env }, capture)
  // 已观察到的非零退出不再生成第二条启动失败记录。
  // 组内执行器仍会用专用退出码把非零结果交给父进程，以便执行后置脚本。
  report.stage = null
  if (status !== 0) throw payloadLaunchError(bridge, status)
}

async function runGameScope(session, input, { report, post }) {
  const { plan } = input
  const outcome = plan.dx12 ? await runDx12Scope(session, input) : await runScope(session, input)
  // 隔离组已经为空，后置脚本仍能撤销本次运行期间设置的外部状态。
  if (outcome.cleanup && post) {
    report.stage = 'post_script'
    await runScript(post, { ...plan.files, env: plan.env }, '游戏启动后脚本失败。')
    report.stage = 'spawn'
  }
  if (outcome.failed) throw payloadFailure
}

export async function runGame(plan, { settings, target, session }, report) {
  const { config, files, proton } = plan
  const { launch } = config
  // 两个脚本都在准备阶段验证，不能在运行结束后才发现保存的路径无效。
  const pre = await configFile(launch.preScript, '游戏启动前脚本不可执行。', constants.X_OK)
  const post = await configFile(launch.postScript, '游戏启动后脚本不可执行。', constants.X_OK)
  // 暂存的 Proton 路径由父进程持有，隔离组与之后的后置脚本共用同一副本。
  report.stage = 'graphics'
  const stage = proton ? await stageGraphics(files.proton, files.prefix, files.graphics) : null
  let runtimeDir
  try {
    if (plan.bridge && !plan.dx12) {
      // 父层持有本次配置，兼容层提前返回时仍保留至游戏组清空。
      await mkdir(plan.bridge.runtimeDir, { mode: 0o700 })
      runtimeDir = plan.bridge.runtimeDir
    }
    const env = stage ? { ...plan.env, PROTONPATH: stage.proton } : plan.env
    report.stage = 'spawn'
    const input = { plan: { ...plan, env }, diagnostics: settings, target, pre }
    await runGameScope(session, input, { report, post })
  } finally {
    // 注册表命令或前置脚本失败也回收独占副本。
    await stage?.cleanup()
    if (runtimeDir) await rm(runtimeDir, { recursive: true, force: true })
  }
}
