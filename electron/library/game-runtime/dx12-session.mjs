import { spawn } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { constants, createReadStream, createWriteStream } from 'node:fs'
import { access, lstat, mkdir, mkdtemp, open, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises'
import { basename, dirname, isAbsolute, join, relative } from 'node:path'
import { pipeline } from 'node:stream/promises'
import { fileURLToPath } from 'node:url'
import { LaunchError } from './environment.mjs'
import { dx12MigotoArgs, windowsPath } from './migoto.mjs'
import { migotoPaths } from './migoto-layout.mjs'
import { isFile, program } from './options.mjs'
import { withoutOwner } from './scope.mjs'
import { managedWwmiClient, stageOriginal } from './wwmi-dx12.mjs'

const proxy = 'd3d12.dll'
const slots = new Set([proxy, 'd3dx.ini', 'mods'])
const job = name => fileURLToPath(new URL(name, import.meta.url))
const prefixMode = '当前发行方启动链没有已验证的 DX12 本体参数传递方式。'
const mountFailed = '无法建立 DX12 3DMigoto 会话，请检查用户命名空间、FUSE 和 mergerfs。'
const bodyChanged = '已登记游戏入口在 DX12 暂存期间发生变化，请重新检查游戏安装。'
const identity = info => `${info.dev}:${info.ino}`
const dosInvalid = /[\\:<>"|?*\p{Cc}]/u
const bridgeMissing = '请在 3DMigoto 管理页选择可读取的 DX12 版 ssmt4-bridge.exe。'
const libraryMissing = '请为当前 DX12 模式部署已登记的 d3d12.dll（可读取的普通文件）。'
const dx12Importer = 'projectbunny'
const adapterImporter = 'zzmidx12'
const adapterMissing = '请部署已登记版本的 ZZMIDX12 配置包。'
const adapterInvalid = 'ZZMIDX12 的 d3dx.ini 与已登记的大小或 SHA-256 不匹配。'
const adapterLimit = 128 * 1024
// 保留匹配到的行尾；Windows 发行包的 CRLF 也属于校验过的内容。
const adapterLoader = /^\[Loader\](\r?\n)[\s\S]*?(?=^\[)/m

export function validateDx12Route(target) {
  if (!target) throw new LaunchError('DX12 3DMigoto 需要已登记的 Windows 本体。')
  if (target.entry.startsWith('C:/') || target.prefixLauncher || target.launcher) throw new LaunchError(prefixMode)
}

export async function validateDx12Entry(target, files, adapter = false, original = false) {
  validateDx12Route(target)
  const base = await realpath(target.gameDir)
  const part = target.entry.split('/')
  const entry = join(base, target.entry)
  // Wine 不能表示含冒号等保留字符的路径；空格和等号不参与 FUSE 分支解析。
  // 入口必须与登记相同，不能通过软链接、绝对路径或手动选取的同名 EXE 改选。
  if (part.some(name => !name || name === '.' || name === '..') || dosInvalid.test(entry) ||
      !/\.exe$/i.test(entry) || entry !== files.executable || await realpath(entry) !== entry || !await isFile(entry)) {
    throw new LaunchError('DX12 3DMigoto 仅支持此游戏登记的 Windows 本体入口。')
  }
  const cwd = relative(base, files.cwd)
  if (cwd === '..' || cwd.startsWith('../')) throw new LaunchError('DX12 3DMigoto 工作目录必须位于已登记的游戏根内。')
  // v2 按规范工作目录启动，不让 Wine 把不可表示的路径解析成其他目录。
  if (dosInvalid.test(files.cwd)) throw new LaunchError('DX12 3DMigoto 工作目录无法表示为 Windows 路径。')
  const body = dirname(entry)
  // 适配器先读工作目录；不能让保存的其他目录遮蔽本体旁的会话配置。
  if (adapter && files.cwd !== body) throw new LaunchError('ZZMIDX12 工作目录必须是已登记本体所在目录。')
  const [bodyInfo, entryInfo] = await Promise.all([lstat(body, { bigint: true }), lstat(entry, { bigint: true }), checkDx12Slots(body, original)])
  if (!bodyInfo.isDirectory() || !entryInfo.isFile()) throw new LaunchError(bodyChanged)
  return { body, entry, bodyIdentity: identity(bodyInfo), entryIdentity: identity(entryInfo) }
}

export async function checkDx12Slots(body, original = false) {
  // Wine 的文件名匹配不区分大小写；悬空链接也占用入口旁的名称。
  const reserved = original ? new Set(['wwmi_dx12', 'wwmi_dx12.ini', 'wwmi_dx12.addon64']) : slots
  const conflict = (await readdir(body)).find(name => reserved.has(name.toLowerCase()))
  if (conflict) throw new LaunchError(`已登记游戏入口旁存在 ${conflict}，DX12 会话不会覆盖该文件或目录。`)
}

export async function resolveDx12Tools() {
  if (!process.getuid() || !process.getgid()) throw new LaunchError('DX12 3DMigoto 需要非 root 的桌面会话。')
  const names = ['bwrap', 'mergerfs', 'unshare', 'setpriv', 'bash', 'mount', 'stat']
  const tools = await Promise.all(names.map(program))
  try {
    await access('/dev/fuse', constants.R_OK | constants.W_OK)
  } catch (cause) {
    throw new LaunchError('DX12 3DMigoto 需要可读取和写入的 /dev/fuse。', { cause })
  }
  return Object.fromEntries(names.map((name, index) => [name, tools[index]]))
}

export function dx12Backend(snapshot) {
  // Rust 只从已验证的游戏映射传递此登记值；不能将任何 DX11 导入器视为 DX12 后端。
  const pin = snapshot?.dx12
  if (pin?.importer !== dx12Importer || !/^v\d+\.\d+\.\d+$/.test(pin.version) ||
      !/^[a-f0-9]{64}$/.test(pin.sha256) || !/^-[a-z][a-z0-9-]{0,62}$/i.test(pin.argument)) {
    throw new LaunchError('此游戏没有已验证登记的 DX12 3DMigoto 后端。')
  }
  return pin
}

export function dx12Source(snapshot) {
  const { sha256 } = dx12Backend(snapshot)
  const source = snapshot.dx12Library
  if (!source || !isAbsolute(source)) throw new LaunchError(libraryMissing)
  return { source, sha256 }
}

export function dx12AdapterSource(snapshot) {
  const pin = snapshot?.dx12?.adapter
  // 标签和摘要均由同一份活动清单给出；具体版本的下载收据由宿主解析。
  if (pin?.id !== adapterImporter || typeof pin.version !== 'string' || !/^V\d+\.\d+\.\d+$/.test(pin.version) ||
      typeof pin.sha256 !== 'string' || !/^[a-f0-9]{64}$/.test(pin.sha256)) {
    throw new LaunchError('此游戏没有已验证登记的 ZZMIDX12 配置。')
  }
  const source = snapshot.adapterIni
  if (typeof source !== 'string' || !isAbsolute(source) || source.includes('\0') || basename(source) !== 'd3dx.ini') {
    throw new LaunchError(adapterMissing)
  }
  return { source, sha256: pin.sha256 }
}

async function withSource(path, message, use) {
  // 用同一描述符检查并读取文件，也保证打开成功后的任何退出路径都会关闭它。
  // O_NONBLOCK 防止误选命名管道时等待；随后仍以真实文件类型为准。
  await using file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
    .catch(cause => { throw new LaunchError(message, { cause }) })
  const info = await file.stat()
  if (!info.isFile() || !info.size) throw new LaunchError(message)
  // 读取结束前不能离开描述符的作用域。
  return await use(file, info)
}

export async function dx12BridgeSource(snapshot) {
  const path = snapshot.options?.executable
  if (!path || !isAbsolute(path)) throw new LaunchError(bridgeMissing)
  return withSource(path, bridgeMissing, () => path)
}

export async function planDx12Bridge(snapshot, { files, args, original }) {
  const source = await dx12BridgeSource(snapshot)
  // 预览不写入文件；启动时原样采用计划中的路径，不借用旧配置或部署目录。
  const root = `/tmp/ssmt4-dx12-${randomUUID()}`
  const directory = join(root, 'bridge'), path = join(directory, 'bridge-config.json')
  // Windows 接收原始参数；适配包身份和挂载前置条件只留在 Linux 会话计划里。
  const config = {
    schemaVersion: 2, backend: 'dx12',
    game: { executable: windowsPath(files.executable), cwd: windowsPath(files.cwd), args: dx12MigotoArgs(args, snapshot, original ? '-dx12' : undefined) },
  }
  return { source, root, directory, path, config, argv: [join(directory, 'ssmt4-bridge.exe'), '--config', windowsPath(path)] }
}

function copySource(source, path, message) {
  return withSource(source, message, file => pipeline(file.createReadStream({ autoClose: false }),
    createWriteStream(path, { flags: 'wx', mode: 0o400 })))
}

async function verifyDigest(bytes, sha256) {
  const hash = createHash('sha256')
  await pipeline(bytes, hash)
  if (hash.digest('hex') !== sha256) throw new LaunchError('DX12 3DMigoto 运行库与已登记的 SHA-256 不匹配。')
}

export function verifyDx12Library({ source, sha256 }) {
  // 只读检查核对当前所选原件，不使用残留的暂存副本。
  return withSource(source, libraryMissing, file => verifyDigest(file.createReadStream({ autoClose: false }), sha256))
}

async function readPinnedAdapter({ source, sha256 }) {
  return withSource(source, adapterMissing, async (file, info) => {
    if (info.size > adapterLimit) throw new LaunchError(adapterInvalid)
    // 从固定句柄最多读取事先观察到的大小，不为使用中增长的文件追加分配。
    const bytes = Buffer.allocUnsafe(info.size)
    for (let offset = 0; offset < bytes.length;) {
      const { bytesRead } = await file.read(bytes, offset, bytes.length - offset, offset)
      if (!bytesRead) throw new LaunchError(adapterInvalid)
      offset += bytesRead
    }
    const digest = createHash('sha256').update(bytes).digest('hex')
    if (digest !== sha256 || (await file.stat()).size !== info.size) throw new LaunchError(adapterInvalid)
    return { bytes, digest }
  })
}

// 依赖报告返回实测摘要；这次读盘不替代稍后的会话校验。
export async function verifyDx12Adapter(snapshot) {
  const { digest } = await readPinnedAdapter(dx12AdapterSource(snapshot))
  return digest
}

async function dx12Config(dx12) {
  const target = basename(dx12.entry)
  if (!dx12.adapter) {
    return `[Loader]\ntarget = ${target}\n\n[Include]\ninclude_recursive = Mods\nexclude_recursive = DISABLED*\n\n[Hunting]\nhunting = 0\n`
  }
  // 只替换已核对摘要的 Loader 段，不交给任何上游加载器。
  const { bytes } = await readPinnedAdapter(dx12.adapter)
  const ini = bytes.toString('utf8')
  if (!adapterLoader.test(ini)) throw new LaunchError('已登记的 ZZMIDX12 d3dx.ini 缺少有效的 Loader 段。')
  return ini.replace(adapterLoader, (_block, newline) => `[Loader]${newline}target = ${target}${newline}${newline}`)
}

async function copyPinnedDll({ source, sha256 }, path) {
  // 校验真正交给 Wine 的副本，不信任只读检测时的原件。
  await copySource(source, path, libraryMissing)
  await verifyDigest(createReadStream(path), sha256)
}

async function optInMods({ dataDir, taskId }) {
  const root = await realpath(dataDir)
  const mods = join(migotoPaths(root, taskId).game, 'ModDX12')
  const stat = await lstat(mods).catch(error => { if (error.code !== 'ENOENT') throw error })
  if (!stat) return
  // 只挂载该游戏明确选择的 DX12 Mod；不跟随旧 Mod 库或外部路径上的链接。
  if (!stat.isDirectory() || await realpath(mods) !== mods ||
      (await readdir(mods, { recursive: true, withFileTypes: true })).some(item => !item.isFile() && !item.isDirectory())) {
    throw new LaunchError('DX12 Mod 目录及其内容必须是实际的目录或文件，不能包含链接。')
  }
  return mods
}

async function withTemporaryView(use, plannedRoot) {
  // 游戏或探测均持有独占短路径；不能删除创建失败的同名目录。
  const root = plannedRoot ?? await mkdtemp('/tmp/ssmt4-dx12-')
  if (plannedRoot) {
    await mkdir(root, { mode: 0o700 }).catch(cause => {
      throw new LaunchError('无法独占创建 DX12 会话暂存目录。', { cause })
    })
  }
  const runtime = join(root, 'runtime'), body = join(root, 'body'), view = join(root, 'view')
  try {
    await Promise.all([mkdir(runtime), mkdir(body), mkdir(view)])
    return await use({ root, runtime, body, view })
  } finally {
    // 游戏组清空或探测进程退场后才回收暂存；不接触原游戏文件。
    await rm(root, { recursive: true, force: true })
  }
}

function bindStagedAssets(args, stage) {
  // 玩家 Mods 与外部插件目录只读映射，任务缓存是唯一例外。
  if (stage.mods) args.push('--ro-bind', stage.mods, join(stage.runtime, 'Mods'))
  if (stage.cache) args.push('--bind', stage.cache, join(stage.root, 'plugin-cache'))
  if (stage.addon) args.push('--ro-bind', stage.addon.directory, join(stage.root, 'addon-base'))
}

function mountCommand(plan, { stage, tools, command }) {
  const { bwrap, mergerfs, unshare, setpriv, bash, mount, stat } = tools
  const managed = plan.original?.reshade
  const target = managed ? managedWwmiClient(plan.body) : plan.body
  // 原游戏路径不变：挂载仅在本次命名空间当中；可写分支指向原正文，后续正常写入保留。
  const args = [bwrap, '--unshare-user', '--uid', '0', '--gid', '0', '--cap-add', 'CAP_SYS_ADMIN', '--cap-add', 'CAP_SETFCAP',
    '--bind', '/', '/', '--dev-bind', '/dev', '/dev', '--chdir', '/', '--clearenv', '--setenv', 'PATH', '/usr/bin:/bin',
    '--bind', target, stage.body, '--ro-bind', stage.runtime, stage.runtime]
  bindStagedAssets(args, stage)
  for (const key of ['XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS', 'ELECTRON_RUN_AS_NODE']) {
    if (process.env[key]) args.push('--setenv', key, process.env[key])
  }
  return args.concat('--', bash, job('./dx12-mount.sh'), stage.body, stage.runtime, stage.view, target, relative(target, plan.entry),
    plan.bodyIdentity, plan.entryIdentity, mergerfs, mount, stat, unshare, setpriv,
    String(process.getuid()), String(process.getgid()), managed ? 'wwmi-dx12-managed' : plan.original ? 'wwmi-dx12' : 'projectbunny',
    stage.addon?.iniPath ?? '', stage.engineIni ?? '', ...command)
}

function mountScope([file, ...args], request, signal) {
  return new Promise((resolve, reject) => {
    // 先清空环境才启动受信工具；游戏配置经 stdin 直接交给已降权的 Node 进程。
    const stderr = signal ? 'ignore' : 'inherit'
    const child = spawn(file, args, { cwd: '/', env: {}, signal, killSignal: 'SIGKILL',
      stdio: withoutOwner(['pipe', 'inherit', stderr]) })
    child.once('error', cause => {
      // 超时也等启动器退场后再回收；启动错误则没有 exit 事件。
      if (cause.name !== 'AbortError') reject(new LaunchError(mountFailed, { cause }))
    })
    child.once('exit', code => {
      if (code === 20 || code === 21 || code === 22) resolve({ cleanup: code !== 22, failed: code !== 20 })
      else if (code === 23) reject(new LaunchError(bodyChanged))
      else if (code === 24) reject(new LaunchError('DX12 会话中缺少已准备的配置或运行库；游戏未启动。'))
      else if (code === 25) reject(new LaunchError('托管 ReShade 暂存期间遇到游戏文件冲突，未覆盖任何文件。'))
      else if (code === 26) reject(new LaunchError('DX12 会话文件绑定挂载失败；游戏未启动。'))
      else reject(new LaunchError(mountFailed))
    })
    child.stdin.on('error', () => {})
    child.stdin.end(request)
  })
}

async function stageDx12Files({ dx12, bridge, files }, stage) {
  try {
    const { runtime } = stage
    // Bridge 与配置独立于游戏视图，原目录中的同名文件无法遮蔽它们。
    await mkdir(bridge.directory, { mode: 0o700 })
    await copySource(bridge.source, bridge.argv[0], bridgeMissing)
    await writeFile(bridge.path, JSON.stringify(bridge.config), { flag: 'wx', mode: 0o400 })
    if (dx12.original) return await stageOriginal(dx12, stage, files)
    const ini = await dx12Config(dx12)
    await copyPinnedDll(dx12.library, join(runtime, proxy))
    await mkdir(join(runtime, 'Mods'))
    await writeFile(join(runtime, 'd3dx.ini'), ini, { flag: 'wx', mode: 0o400 })
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError('无法暂存本次 DX12 会话所需的文件。', { cause })
  }
}

export async function runDx12Scope(session, input) {
  const { dx12, bridge } = input.plan
  return withTemporaryView(async stage => {
    await stageDx12Files(input.plan, stage)
    if (!dx12.original) stage.mods = await optInMods(dx12)
    const command = [process.execPath, job('./dx12-scope.mjs'), 'scope', session]
    const tools = await resolveDx12Tools()
    return mountScope(mountCommand(dx12, { stage, tools, command }), JSON.stringify(input))
  }, bridge.root)
}

export async function probeDx12Mount(tools) {
  const resolved = tools ?? await resolveDx12Tools()
  return withTemporaryView(async stage => {
    // 和启动使用同一挂载及降权路径，但只在独占目录验证可见性和写回，不加载 DLL。
    const body = join(stage.root, 'probe'), entry = join(body, 'probe.exe')
    try {
      await mkdir(body)
      await Promise.all([writeFile(entry, ''), writeFile(join(stage.runtime, proxy), 'read'),
        writeFile(join(stage.runtime, 'd3dx.ini'), '[Loader]'), mkdir(join(stage.runtime, 'Mods'))])
    } catch (cause) {
      throw new LaunchError('无法准备 DX12 挂载探测文件。', { cause })
    }
    const plan = await validateDx12Entry({ gameDir: body, entry: basename(entry) }, { executable: entry, cwd: body })
    const command = [resolved.bash, '-ec', '[[ "$EUID" != 0 && $(<"$1/d3d12.dll") == read ]]; printf write > "$1/written"; exit 20',
      'dx12-probe', body]
    const args = mountCommand(plan, { stage, tools: resolved, command })
    // 探测不会启动游戏组，可用 PID 命名空间确保超时时回收 FUSE 和全部子进程。
    args.splice(1, 0, '--unshare-pid', '--die-with-parent')
    const { failed } = await mountScope(args, '', AbortSignal.timeout(3500))
    if (failed || await readFile(join(body, 'written'), 'utf8').catch(() => '') !== 'write') throw new LaunchError(mountFailed)
  })
}

export function dx12Environment(env, managedReshade = false) {
  const names = managedReshade ? /^(?:\*)?dxgi(?:\.dll)?$/i : /^(?:\*)?(?:d3d12(?:core)?|dxgi)(?:\.dll)?$/i
  const other = (env.WINEDLLOVERRIDES ?? '').split(';').flatMap(rule => {
    const equals = rule.indexOf('=')
    if (equals < 0) return []
    const remaining = rule.slice(0, equals).split(',').filter(name => !names.test(name.trim()))
    return remaining.length ? [remaining.join(',') + rule.slice(equals)] : []
  })
  // 托管 ReShade 仅替换 DXGI；ProjectBunny 另接管 D3D12 并转发到 Proton 的 VKD3D。
  const selected = managedReshade ? 'dxgi=n' : 'd3d12,d3d12core,dxgi=n'
  return { ...env, ...(managedReshade ? {} : { PROTON_USE_WINED3D: '0' }), WINEDLLOVERRIDES: [...other, selected].join(';') }
}
