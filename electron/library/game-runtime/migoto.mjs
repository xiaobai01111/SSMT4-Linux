import { lstat, mkdtemp, readFile, readdir, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join, relative } from 'node:path'
import { parseArguments } from './arguments.mjs'
import { LaunchError } from './environment.mjs'
import { deploymentFiles, migotoPaths, prepareMigotoFiles, xxmiKey } from './migoto-layout.mjs'
import { isFile, program } from './options.mjs'

export const windowsPath = path => 'Z:' + path.replaceAll('/', '\\')
const priorities = { idle: 'Low', belowNormal: 'Below Normal', normal: 'Normal', aboveNormal: 'Above Normal', high: 'High' }
const disabledCommand = { enabled: false, cmd: '', wait: true }
const toggle = (on, off) => ({ on, off })
// 鸣潮使用 UE 开关，绝区零使用自定义开关，其余登记的导入器使用 Unity 开关。
const dx11Flags = { wwmi: '-dx11', zzmi: '-use-d3d11', efmi: '-force-d3d11',
  gimi: '-force-d3d11', srmi: '-force-d3d11', himi: '-force-d3d11' }
const graphicsFlag = /^-{1,2}(?:(?:(?:force|use)-)?d3d(?:11|12)(?:-(?:no-)?singlethreaded)?|dx(?:11|12)|(?:force-)?(?:vulkan|glcore\d*|opengl(?:core)?|metal)|sm6)(?:=|$)/i

// Bridge 的配置组名及 INI 键名来自 Windows 契约，不从页面接收任意键。
function iniSettings(forceRendering) {
  const settings = {
    calls_logging: { Logging: { calls: toggle('1', '0') } },
    debug_logging: { Logging: { debug: toggle('1', '0') } },
    mute_warnings: { Logging: { show_warnings: toggle('0', '1') } },
    enable_hunting: { Hunting: { hunting: toggle('2', '0') } },
    dump_shaders: { Hunting: { marking_actions: toggle('clipboard hlsl asm regex', 'clipboard') } },
  }
  if (forceRendering) settings.enforce_rendering = { Rendering: { texture_hash: '1', track_texture_updates: '1' } }
  return settings
}

// Bridge 将数组拼为 Windows 命令行；在边界内保留空参数、引号和尾随反斜杠。
function windowsArgument(value) {
  if (value && !/[\s"]/.test(value)) return value
  return '"' + value.replace(/(\\*)"/g, '$1$1\\"').replace(/\\+$/, '$&$&') + '"'
}

function launchArgs(args, options, importer) {
  // 用户的附加参数只传给游戏，不能换掉既有 Proton 入口。
  const extra = parseArguments(options.arguments)
  if (extra.marker >= 0) throw new LaunchError('3DMigoto 附加参数不能包含 %command%。')
  if (!Object.hasOwn(dx11Flags, importer)) throw new LaunchError('此导入器没有已登记的 DX11 启动参数。')
  // 先合并游戏配置和 Bridge 附加参数，再统一去除互斥的渲染开关。
  const compatible = args.concat(extra.args).filter(arg => !graphicsFlag.test(arg))
  compatible.push(dx11Flags[importer])
  return compatible.map(windowsArgument)
}

function gameConfig(files, args, { options, importer }) {
  const exe = basename(files.executable)
  return { start_exe: exe, start_args: launchArgs(args, options, importer), work_dir: windowsPath(files.cwd), process_name: exe,
    process_start_method: options.method === 'shell' ? 'Shell' : 'Native', process_priority: priorities[options.priority], process_timeout: options.timeout }
}

function publisherPath(path) {
  if (!path || !isAbsolute(path) || /[\\:<>"|?*\p{Cc}]/u.test(path)) {
    throw new LaunchError('3DMigoto 的启动器和游戏本体需要可用的 Windows 路径。')
  }
  return windowsPath(path)
}

async function isPublisherBody(body, launcher) {
  if (!/\.exe$/i.test(body) || await realpath(body).catch(() => '') !== body || !await isFile(body)) return false
  const info = await lstat(body, { bigint: true })
  if (info.nlink === 1n) return body !== launcher
  // 相同的 inode 不能通过另一个相对名称被当作正文。
  const start = await lstat(launcher, { bigint: true })
  return info.ino !== start.ino || info.dev !== start.dev
}

async function publisherBody(snapshot, target, files) {
  // C: 只信任宿主检查过的关联；分离启动器则沿用同一收据下的已登记正文。
  const root = files.entryInPrefix ? undefined : await realpath(target.gameDir).catch(() => '')
  const body = files.entryInPrefix ? snapshot.publisherBody : root && join(root, target.entry)
  if (!body || (root && relative(root, body).startsWith('../')) || !await isPublisherBody(body, files.executable)) {
    throw new LaunchError('3DMigoto 需要已登记且可读取的游戏本体 EXE，不能选择官方启动器。')
  }
  return body
}

async function publisherGame(snapshot, { target, files, args }) {
  const body = await publisherBody(snapshot, target, files)
  const { options } = snapshot
  // 参数由官方启动器交给本体，不把游戏参数或 DX11 开关误传给启动器。
  if (args.length || options.arguments.trim()) {
    throw new LaunchError('请清空游戏和 3DMigoto 附加参数，在发行方启动器内配置游戏参数和 DirectX 11。')
  }
  const game = { start_exe: publisherPath(files.executable), start_args: [], work_dir: publisherPath(dirname(body)),
    process_name: publisherPath(body), process_start_method: 'Publisher',
    process_priority: priorities[options.priority], process_timeout: options.timeout }
  return { body, game }
}

function runtimeConfig(options, publisher) {
  // 不将 Bridge 的可选命令和安全开关透传给界面。
  return { use_hook: !publisher && options.injection === 'hook', use_dll_drop: false, enforce_rendering: options.forceRendering,
    enable_hunting: options.hunting, dump_shaders: options.exportShaders, mute_warnings: options.silentWarnings,
    calls_logging: options.callLogging, debug_logging: options.debugLogging, unsafe_mode: false, xxmi_dll_init_delay: options.delay }
}

function bridgePaths(dataDir, paths, executable) {
  return { app_root: windowsPath(dataDir), importer_folder: windowsPath(paths.importer), packages_folder: windowsPath(paths.libraries),
    game_folder: windowsPath(dirname(executable)), game_exe: basename(executable), cache_folder: windowsPath(paths.task),
    mod_folder: windowsPath(paths.mods), shader_fixes_folder: windowsPath(paths.shaders), d3dx_ini: windowsPath(paths.ini) }
}

export async function planMigoto(snapshot, { config: profile, target, files, args }) {
  if (!snapshot || !profile.launch.migotoEnabled || profile.runtime.mode !== 'proton') return
  const { dataDir, taskId, importer, options } = snapshot
  if (target.launcher) throw new LaunchError('此游戏已配置另一 Windows 启动前置，不能同时使用 3DMigoto。')
  const publisher = files.entryInPrefix || Boolean(target.prefixLauncher)
  const route = publisher ? await publisherGame(snapshot, { target, files, args }) : undefined
  if (!route) await verifyDirectEntry(target, files)
  const paths = migotoPaths(dataDir, taskId)
  const path = join(paths.task, 'bridge-config.json')
  const config = {
    schemaVersion: 1, importer: importer.toUpperCase(), paths: bridgePaths(dataDir, paths, route?.body ?? files.executable),
    game: route?.game ?? gameConfig(files, args, snapshot), migoto: runtimeConfig(options, publisher), d3dx_ini: iniSettings(options.forceRendering),
    extra_libraries: { enabled: false, paths: [] }, custom_launch: { enabled: false, cmd: '', inject_mode: '' },
    pre_launch: disabledCommand, post_load: disabledCommand, jadeite: { enabled: false, exe_path: '' },
  }
  return { path, paths, options, config, publisherBody: route?.body, argv: [paths.bridge, '--config', windowsPath(path)] }
}

async function verifyDirectEntry(target, files) {
  // 只给登记入口授权；手动选择的同名程序或外部根以外的工作目录不能用于导入器。
  const entry = await realpath(join(target.gameDir, target.entry))
  if (entry !== files.executable || !/\.exe$/i.test(entry)) throw new LaunchError('3DMigoto 仅支持此游戏登记的 Windows 入口。')
  if (target.imported) {
    const scope = relative(await realpath(target.gameDir), files.cwd)
    if (scope === '..' || scope.startsWith('../')) throw new LaunchError('3DMigoto 工作目录必须位于已登记的外部游戏根内。')
  }
}

async function publishDeployment(plan, pending) {
  const target = join(plan.paths.task, 'deployment.json')
  try {
    // 安装清单按任务目录取相对位置；清理始终使用原生端持有的任务目录句柄。
    const entry = await lstat(target)
    if (!entry.isFile()) throw new LaunchError('3DMigoto 部署记录必须是普通文件。')
    const { importerId } = JSON.parse(await readFile(target, 'utf8'))
    // 活动清单可能更换游戏绑定，不能把旧导入器当成新导入器使用。
    if (importerId && importerId.toUpperCase() !== plan.config.importer) {
      throw new LaunchError('已部署的导入器与游戏不匹配，请先取消旧部署。')
    }
    return
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
  }
  const record = await deploymentFiles(plan.paths.task, plan.config.importer)
  const path = join(pending, 'deployment.json')
  const written = writeFile(path, JSON.stringify(record, null, 2), { flag: 'wx', mode: 0o600 })
  await written
  return rename(path, target)
}

export async function prepareMigoto(plan, cwd) {
  // Wine 按不区分大小写的名称查找，避免 Bridge 改名游戏已有的配置。
  const conflict = (await readdir(cwd)).some(name => name.toLowerCase() === 'd3dx.ini')
  if (conflict) throw new LaunchError('游戏工作目录已存在 d3dx.ini，请先处理冲突；文件没有被修改。')
  // 完整校验和私有目录部署完成后才向 Bridge 发布本次快照。
  const signatures = await prepareMigotoFiles(plan.paths, plan.options)
  const config = { ...plan.config, signatures: { xxmi_public_key: xxmiKey, deployed_migoto_signatures: signatures } }
  // 采用独占的临时目录；上次进程中断留下的暂存文件不会阻止本次启动。
  const pending = await mkdtemp(join(plan.paths.task, '.config-'))
  try {
    await publishDeployment(plan, pending)
    const path = join(pending, 'bridge-config.json')
    await writeFile(path, JSON.stringify(config), { flag: 'wx', mode: 0o600 })
    await rename(path, plan.path)
  } finally {
    await rm(pending, { recursive: true, force: true })
  }
}

export async function launchWithMigotoCompiler(plan) {
  if (!plan.bridge) return plan
  const name = 'd3dcompiler_47.dll'
  const source = join(plan.bridge.paths.libraries, name)
  const target = join(plan.files.prefix, 'pfx', 'drive_c', 'windows', 'system32', name)
  // 注册表步骤先初始化前缀。只绑定已有槽位，不让 bwrap 在宿主前缀创建文件。
  if (!await isFile(target)) throw new LaunchError('Proton 前缀缺少 d3dcompiler_47.dll，无法为 3DMigoto 选择编译器。')
  const bwrap = await program('bwrap')
  // XXMI 按名称导入编译器；把 system32 的候选项换成会话内的已验签版本。
  // 禁用仓不是加载路径，即使 INI 显式引用它，Proton 会话也只能看到空目录。
  const command = [bwrap, '--bind', '/', '/', '--dev-bind', '/dev', '/dev', '--ro-bind', source, target,
    '--tmpfs', plan.bridge.paths.disabledMods, '--', ...plan.command]
  // 仅覆盖编译器；保留其他 DLL 的规则，且不让 Proton 回退到 Wine 内置版本。
  const overrides = [plan.env.WINEDLLOVERRIDES, 'd3dcompiler_47=n'].filter(Boolean).join(';')
  return { ...plan, command, env: { ...plan.env, WINEDLLOVERRIDES: overrides } }
}
