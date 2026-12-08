import { randomUUID } from 'node:crypto'
import { lstat, readdir, realpath, writeFile } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join, relative } from 'node:path'
import { parseArguments } from './arguments.mjs'
import { LaunchError } from './environment.mjs'
import { prepareDx11Ini } from './migoto-ini.mjs'
import { migotoPaths, prepareMigotoFiles } from './migoto-layout.mjs'
import { isFile, program } from './options.mjs'

export const windowsPath = path => 'Z:' + path.replaceAll('/', '\\')
const priorities = { idle: 'Low', belowNormal: 'Below Normal', normal: 'Normal', aboveNormal: 'Above Normal', high: 'High' }
// 鸣潮使用 UE 开关，绝区零使用自定义开关，其余登记的导入器使用 Unity 开关。
const dx11Flags = { wwmi: '-dx11', zzmi: '-use-d3d11', efmi: '-force-d3d11',
  gimi: '-force-d3d11', srmi: '-force-d3d11', himi: '-force-d3d11' }
const graphicsFlag = /^-{1,2}(?:(?:(?:force|use)-)?d3d(?:11|12)(?:-(?:no-)?singlethreaded)?|dx(?:11|12)|(?:force-)?(?:vulkan|glcore\d*|opengl(?:core)?|metal)|sm6)(?:=|$)/i

// Bridge 将数组拼为 Windows 命令行；在边界内保留空参数、引号和尾随反斜杠。
function windowsArgument(value) {
  if (value && !/[\s"]/.test(value)) return value
  return '"' + value.replace(/(\\*)"/g, '$1$1\\"').replace(/\\+$/, '$&$&') + '"'
}

function rendererArgs(args, options, flag) {
  // 用户的附加参数只传给游戏，不能换掉既有 Proton 入口。
  const extra = parseArguments(options.arguments)
  if (extra.marker >= 0) throw new LaunchError('3DMigoto 附加参数不能包含 %command%。')
  // 先合并两处附加参数，再去除同类渲染开关以及用户重复填写的登记参数。
  const selected = flag.toLowerCase()
  const compatible = args.concat(extra.args).filter(arg => !graphicsFlag.test(arg) && arg.split('=', 1)[0].toLowerCase() !== selected)
  compatible.push(flag)
  return compatible
}

export function dx12MigotoArgs(args, { options, dx12 }, flag = dx12.argument) {
  return rendererArgs(args, options, flag)
}

function gameConfig(files, args, { options, importer }) {
  if (!Object.hasOwn(dx11Flags, importer)) throw new LaunchError('此导入器没有已登记的 DX11 启动参数。')
  const exe = basename(files.executable)
  return { start_exe: exe, start_args: rendererArgs(args, options, dx11Flags[importer]).map(windowsArgument), work_dir: windowsPath(files.cwd), process_name: exe,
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

export async function planMigoto(snapshot, { config: profile, target, files, args }) {
  if (!snapshot || !profile.launch.migotoEnabled || profile.runtime.mode !== 'proton') return
  const { dataDir, taskId, importer, options } = snapshot
  if (target.launcher) throw new LaunchError('此游戏已配置另一 Windows 启动前置，不能同时使用 3DMigoto。')
  const publisher = files.entryInPrefix || Boolean(target.prefixLauncher)
  const route = publisher ? await publisherGame(snapshot, { target, files, args }) : undefined
  if (!route) await verifyDirectEntry(target, files)
  const paths = migotoPaths(dataDir, taskId)
  const runtimeDir = `/tmp/ssmt4-dx11-${randomUUID()}`
  const path = join(runtimeDir, 'bridge-config.json'), ini = join(runtimeDir, 'd3dx.ini')
  const executable = route?.body ?? files.executable
  // 包、配置模板、用户 Mod 仓及签名清单归 Linux；Windows 只获得本次启动与加载所需的值。
  const config = {
    schemaVersion: 3, backend: 'dx11',
    paths: { importer_folder: windowsPath(paths.importer), game_folder: windowsPath(dirname(executable)), game_exe: basename(executable) },
    game: route?.game ?? gameConfig(files, args, snapshot), migoto: { use_hook: !publisher && options.injection === 'hook' },
  }
  return { path, ini, runtimeDir, paths, importer, options, config, publisherBody: route?.body,
    argv: [paths.bridge, '--config', windowsPath(path)] }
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

export async function prepareMigoto(plan, files, resolution) {
  const executable = plan.publisherBody ?? files.executable
  const body = dirname(executable)
  // 已有配置可能遮蔽私有导入器；报错而不是备份、改名或删除玩家的文件。
  for (const dir of new Set([body, plan.publisherBody ? body : files.cwd])) {
    if ((await readdir(dir)).some(name => name.toLowerCase() === 'd3dx.ini')) {
      throw new LaunchError('游戏入口或工作目录已存在 d3dx.ini，请先处理冲突；文件没有被修改。')
    }
  }
  const { paths, options, importer } = plan
  const signatures = await prepareMigotoFiles(paths, importer)
  await prepareDx11Ini({ paths, output: plan.ini, options, importer, executable, resolution })
  const configText = JSON.stringify({ ...plan.config, signatures })
  return await writeFile(plan.path, configText, { flag: 'wx', mode: 0o600 })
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
  // 禁用仓用空目录遮蔽；生成的 INI 也只绑定到会话视图。
  const command = [bwrap, '--bind', '/', '/', '--dev-bind', '/dev', '/dev', '--ro-bind', source, target,
    '--ro-bind', plan.bridge.ini, plan.bridge.paths.ini, '--tmpfs', plan.bridge.paths.disabledMods, '--', ...plan.command]
  // 仅覆盖编译器；保留其他 DLL 的规则，且不让 Proton 回退到 Wine 内置版本。
  const overrides = [plan.env.WINEDLLOVERRIDES, 'd3dcompiler_47=n'].filter(Boolean).join(';')
  const env = { ...plan.env, WINEDLLOVERRIDES: overrides }
  if (plan.proton?.umu) {
    env.PRESSURE_VESSEL_FILESYSTEMS_RO = [env.PRESSURE_VESSEL_FILESYSTEMS_RO, plan.bridge.runtimeDir].filter(Boolean).join(':')
  }
  return { ...plan, command, env }
}
