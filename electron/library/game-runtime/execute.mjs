import { diagnostics } from './capture/diagnostics.mjs'
import { processStatus } from './process-status.mjs'
import { spawn } from 'node:child_process'
import { constants } from 'node:fs'
import { lstat, realpath, symlink } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join } from 'node:path'
import { gameArguments } from './arguments.mjs'
import { LaunchError, launchEnvironment } from './environment.mjs'
import { bundledGraphicsPath, stageGraphics } from './graphics.mjs'
import { launchWithMigotoCompiler, planMigoto, prepareMigoto, windowsPath } from './migoto.mjs'
import { directory, isFile, program, resolveGraphics, resolveProton } from './options.mjs'
import { checkPrefixLauncherOptions, prefixLauncherEntry } from './prefix-launcher.mjs'
import { payloadFailure, runScope, withoutOwner } from './scope.mjs'

const versions = new Set(['7', '10', '11'])
const screen = /^([1-9][0-9]{0,4})x([1-9][0-9]{0,4})$/i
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

async function configFile(path, message, mode = constants.R_OK) {
  if (!path) return undefined
  if (!isAbsolute(path) || !await isFile(path, mode)) throw new LaunchError(message)
  return realpath(path)
}

function gamescopeArguments(proton) {
  const { gamescopeResolution, gamescopeRefresh, gamescopeFullscreen } = proton
  const args = []
  if (gamescopeResolution) {
    const size = screen.exec(gamescopeResolution.trim())
    if (!size) throw new LaunchError('Gamescope 分辨率须使用宽度x高度格式。')
    args.push('-w', size[1], '-h', size[2])
  }
  // 旧草稿允许小数，Gamescope 的 -r 只接受整数 Hz。
  if (gamescopeRefresh >= 0.5) args.push('-r', String(Math.round(gamescopeRefresh)))
  if (gamescopeFullscreen) args.push('-f')
  return args
}

async function wrappers(proton) {
  const args = gamescopeArguments(proton)
  // Gamescope 先建立会话，MangoHud 和 GameMode 再包裹游戏命令。
  const result = args.length ? [await program('gamescope'), ...args, '--'] : []
  if (proton.gameMode) result.push(await program('gamemoderun'))
  if (proton.mangoHud) result.push(await program('mangohud'))
  return result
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

async function argv(config, files, gameDir) {
  const [dxvk, vkd3d] = await Promise.all(['dxvk', 'vkd3d'].map(kind => componentPath(kind, config, files)))
  const parsed = gameArguments(config.launch.args, {
    GAME_DIR: gameDir, PREFIX: files.prefix, PROTON_DIR: files.proton,
    DXVK_DIR: dxvk, VKD3D_DIR: vkd3d,
  })
  const { runtime } = config
  const d3d12 = runtime.mode === 'proton' && !runtime.proton.disableD3d12
    && runtime.dxvk.version !== 'disabled' && runtime.vkd3d.version !== 'disabled'
  if (d3d12 && runtime.vkd3d.forceDx12 && !parsed.args.includes('-dx12')) parsed.args.push('-dx12')
  return parsed
}

async function argumentWrapper([name, ...args]) {
  if (name === undefined) return []
  if (/^[\w.+-]+$/.test(name)) return [await program(name), ...args]
  const path = await configFile(name, '启动参数中的包装程序不可执行。', constants.X_OK)
  if (!path) throw new LaunchError('启动参数中的包装程序不可执行。')
  return [path, ...args]
}

async function prepareProton(root, config, context) {
  const { files, prefixPath } = context
  const { proton, dxvk } = config.runtime
  if (!versions.has(proton.windows)) throw new LaunchError('请选择有效的 Windows 版本。')
  const [umu, tool, graphics, dxvkConfig, registry, wrapperCommands, prefix] = await Promise.all([
    proton.pressureVessel === false ? undefined : program('umu-run'),
    resolveProton(root, proton), resolveGraphics(root, config.runtime),
    configFile(dxvk.version === 'disabled' ? '' : dxvk.configFile, 'DXVK 配置文件不可读。'),
    configFile(proton.registryFile, '游戏注册表文件不可读。'), wrappers(proton),
    directory(prefixPath, '游戏的 Wine Prefix 不可用。'),
  ])
  Object.assign(files, { proton: tool, prefix, graphics, dxvkConfig })
  return { registry, umu, wrapperCommands, windows: proton.windows }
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

export async function planGame(root, request) {
  const { config, target, lockedPrefix, migoto } = request
  const native = config.runtime.mode === 'native'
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
  const bridge = await planMigoto(migoto, { config, target, files, args: parsed.args })
  const windowsLauncher = bridge ? undefined : await windowsEntry(target, proton)
  const invocation = await commandPlan({ files, proton, windowsLauncher, bridge, ...parsed })
  return { config, files, proton, bridge, ...invocation, ...launchEnvironment(request, files) }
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
  return new LaunchError(bridge ? `3DMigoto Bridge 启动失败（${status}）。` : gameFailure(status))
}

export async function runPayload(plan, { settings, target, pre }, report) {
  const { files, proton, bridge } = plan
  const context = { ...files, env: plan.env }
  report.stage = 'pre_script'
  await runScript(pre, context, '游戏启动前脚本失败。')
  if (bridge) {
    report.stage = 'preparation'
    await prepareMigoto(bridge, bridge.publisherBody ? dirname(bridge.publisherBody) : files.cwd)
  }
  // 原生模式不需要在专用会话内执行 Wine 注册表命令。
  report.stage = 'registry'
  if (proton) await updateRegistry(plan, context, target)
  report.stage = 'spawn'
  // 注册表及启动前后脚本仍使用原环境，只有 Bridge 及其后代看到签名编译器。
  const launch = await launchWithMigotoCompiler(plan)
  // 诊断只看到入组后实际执行的命令，PID 可能对应最外层包装器。
  const capture = settings ? await diagnostics(launch, settings, target, undefined, true).catch(() => {
    report.captureUnavailable = true
  }) : undefined
  report.capture = capture
  // Bridge 只报告启动结果；父层继续等待已有的游戏 cgroup 清空。
  const { status } = await runProcess(launch.command, { ...context, env: capture?.env ?? launch.env }, capture)
  // 已观察到的非零退出不再生成第二条启动失败记录。
  // 组内执行器仍会用专用退出码把非零结果交给父进程，以便执行后置脚本。
  report.stage = null
  if (status !== 0) throw payloadLaunchError(bridge, status)
}

export async function runGame(plan, { settings, target, session }, report) {
  const { config, files, proton } = plan
  const { launch } = config
  // 两个脚本都在准备阶段验证，不能在运行结束后才发现保存的路径无效。
  report.stage = 'pre_script'
  const pre = await configFile(launch.preScript, '游戏启动前脚本不可执行。', constants.X_OK)
  report.stage = 'post_script'
  const post = await configFile(launch.postScript, '游戏启动后脚本不可执行。', constants.X_OK)
  // 暂存的 Proton 路径由父进程持有，隔离组与之后的后置脚本共用同一副本。
  report.stage = 'graphics'
  const stage = proton ? await stageGraphics(files.proton, files.prefix, files.graphics) : null
  try {
    const env = stage ? { ...plan.env, PROTONPATH: stage.proton } : plan.env
    report.stage = 'spawn'
    const outcome = await runScope(session, { plan: { ...plan, env }, diagnostics: settings, target, pre })
    // 隔离组已经为空，后置脚本仍能撤销本次运行期间设置的外部状态。
    if (outcome.cleanup) {
      report.stage = 'post_script'
      await runScript(post, { ...files, env }, '游戏启动后脚本失败。')
    }
    if (outcome.failed) throw payloadFailure
  } finally {
    // 注册表命令或前置脚本失败也回收独占副本。
    await stage?.cleanup()
  }
}
