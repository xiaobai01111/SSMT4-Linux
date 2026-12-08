import { constants as fs } from 'node:fs'
import { lstat, open } from 'node:fs/promises'
import { basename, dirname, resolve } from 'node:path'
import { lineCapture } from './line-capture.mjs'
import { protonHeader } from './proton-header.mjs'

const flags = fs.O_RDONLY | fs.O_NOFOLLOW | fs.O_NONBLOCK
const anchorSize = 64
const uid = BigInt(process.getuid())
// 不改变组件拥有的文件：所有打开均为只读、非阻塞、不沿叶子链接。
const unsupported = Symbol('unsupported path')
const changed = Symbol('changed while reading')
// 这些组件将日志重定向而不是复制。DXVK 和 NVAPI 另写的日志是控制台的副本，不读取。
const fileOutputs = [
  ['VKD3D_LOG_FILE', 'vkd3d.log', 'vkd3d', 'graphics.vkd3d'],
  ['GST_DEBUG_FILE', 'gstreamer.log', 'gstreamer', 'runtime.gstreamer'],
]

function protonPath({ env, files }) {
  // UMU 1.4 从 GAMEID=umu-default 导出 SteamGameId=default，不扫描目录猜其他文件名。
  const steamId = /^umu-(\d{1,10}|default)$/.exec(env.GAMEID ?? '')?.[1]
  const dir = env.PROTON_LOG_DIR ?? files.prefix
  return dir && steamId ? resolve(files.cwd, dir, `steam-${steamId}.log`) : null
}

function outputs(plan) {
  const { env, files } = plan, result = []
  if (env.PROTON_LOG && env.PROTON_LOG !== '0') result.push(['proton', 'runtime.proton', protonPath(plan)])
  for (const [key, name, kind, target] of fileOutputs) {
    const path = env[key]
    if (path) result.push([kind, target, basename(path) === name ? resolve(files.cwd, path) : null])
  }
  return result
}

function sameFile(a, b) {
  return a?.ino === b.ino && a?.dev === b.dev
}

function readable(stat, retired = false) {
  // 只在排空已固定的旧句柄时允许 0 链接；多个链接始终意味着目标并不专属于该文件。
  const expectedLinks = stat.nlink === 1n || (retired && stat.nlink === 0n)
  if (!expectedLinks || !stat.isFile() || stat.uid !== uid) throw unsupported
  if (stat.size > BigInt(Number.MAX_SAFE_INTEGER)) throw unsupported
}

async function leafStat(path) {
  try { return await lstat(path, { bigint: true }) }
  catch (error) { if (error.code !== 'ENOENT') throw error }
}

async function readExact(file, buffer, position) {
  // 读取期间尺寸下降时只标注缺口，不能把读到的前半部分混入既有行。
  if (!buffer.length) return
  const { bytesRead } = await file.read(buffer, 0, buffer.length, position)
  if (bytesRead !== buffer.length) throw changed
}

async function checkpoint(file, stat) {
  // 只缓存固定长尾锚点用于比对和判定 LF，不缓存上一次运行的日志正文。
  const size = Number(stat.size), tail = Buffer.allocUnsafe(Math.min(anchorSize, size))
  await readExact(file, tail, size - tail.length)
  return { size, mtime: stat.mtimeNs, tail }
}

async function agrees(file, before, scratch) {
  const anchor = scratch.subarray(0, before.tail.length)
  await readExact(file, anchor, before.size - anchor.length)
  return before.tail.equals(anchor)
}

function newLines(source, fresh) {
  source.fresh = fresh
  source.lines = lineCapture(source.target, source.sink, fresh && source.kind === 'proton' ? protonHeader(source.plan, source.sink.isPrivate) : undefined)
}

// 独立持有 O_PATH 的时间只覆盖身份检查与打开读端，之后只保留读句柄。
async function attach(source, expected, existing) {
  // Linux O_PATH 固定 inode，但不触碰设备或 FIFO；类型通过后才打开读端。
  const handle = await open(source.path, 0x200000 | fs.O_NOFOLLOW)
  let file
  try {
    const st = await handle.stat({ bigint: true })
    if (!sameFile(expected, st)) throw changed
    readable(st)
    file = await open(`/proc/self/fd/${handle.fd}`, fs.O_RDONLY | fs.O_NONBLOCK)
    const before = existing && st.size !== 0n ? await checkpoint(file, st) : undefined
    source.before = before
    newLines(source, !before)
    // 已有文件以启动前的末字节确定边界；旧末尾为 LF 时首个完整追加行可直接读取。
    if (before) source.lines.skip(before.tail.at(-1) === 10)
    source.identity = st
    source.uncertain = false
    source.file = file
    file = undefined
  } finally { await file?.close(); await handle.close() }
}

// 文件读不到或跳过任意字节时，不推测缺了多少条记录。
function gap(source, issue) {
  source.sink.gap()
  if (issue) source.issue = issue
}

function resetAtZero(source) {
  if (!source.before && !source.uncertain) return
  // 只有观察到归零才为同 inode 开启新头部；在此之前的未分割尾行属于旧世代。
  source.lines.finish()
  newLines(source, true)
  source.before = undefined
  source.uncertain = false
}

function markUncertainBoundary(source, after) {
  gap(source, 'generationUnknown')
  source.lines.skip(after.tail.at(-1) === 10)
  source.before = after
  source.uncertain = false
  source.fresh = false
}

async function hasAppendBoundary(source, after, scratch) {
  if (source.uncertain) return false
  if (!source.before) return true
  // 尾部锚点只能证明边界与追加一致；发现覆盖或无法定位旧边界时不从零回读。
  if (after.size <= source.before.size) return false
  return agrees(source.file, source.before, scratch)
}

// 数据到达行解析器前再核对快照；正常增长可留给下一轮，覆盖或缩短不能拼接。
async function confirmSnapshot(source, after, { scratch, retired }) {
  const now = await source.file.stat({ bigint: true })
  readable(now, retired)
  const size = Number(now.size)
  if (size < after.size) throw changed
  if (now.mtimeNs === after.mtime) return
  if (size === after.size || !await agrees(source.file, after, scratch)) throw changed
}

function spans(source, bytes, size) {
  const offset = source.before?.size ?? 0, available = size - offset
  if (available <= bytes.length) return [offset, 0, available, false]
  // 首次确定为本次世代时保留开头预算，跳过中间并让尾部错误继续可见。
  const head = source.fresh ? Math.max(0, bytes.length / 2 - offset) : 0
  return [offset, head, bytes.length - head, true]
}

// 切片共享同一受限缓冲，不为了保留头部额外增加每次采样的读取额度。
async function readAppend(source, after, options) {
  const { bytes } = options
  const [offset, headLength, tailLength, overflow] = spans(source, bytes, after.size)
  const head = bytes.subarray(0, headLength), tail = bytes.subarray(headLength, headLength + tailLength)
  await readExact(source.file, head, offset)
  await readExact(source.file, tail, after.size - tailLength)
  await confirmSnapshot(source, after, options)
  if (head.length) source.lines.chunk(head)
  if (overflow) {
    source.fresh = false
    gap(source); source.lines.skip()
  }
  source.lines.chunk(tail)
  source.before = after
  source.collected = true
}

async function drain(source, buffers, retired) {
  const stat = await source.file.stat({ bigint: true })
  readable(stat, retired)
  if (stat.size === 0n) return resetAtZero(source)
  const { before } = source
  if (!source.uncertain && before?.size === Number(stat.size) && before.mtime === stat.mtimeNs) return
  const after = await checkpoint(source.file, stat)
  if (!await hasAppendBoundary(source, after, buffers.scratch)) return markUncertainBoundary(source, after)
  await readAppend(source, after, { ...buffers, retired })
}

function failureState(error) {
  return error === unsupported || ['ELOOP', 'ENOTDIR'].includes(error.code) ? 'unsupportedPath' : 'readFailed'
}

function failed(source, error) {
  if (error !== changed) return gap(source, failureState(error))
  gap(source, 'generationUnknown')
  source.uncertain = true
  source.lines?.skip()
}

async function drainCurrent(source, buffers, retired) {
  try { await drain(source, buffers, retired) }
  catch (error) { failed(source, error) }
}

// 路径暂时消失时保留句柄，以便轮换后的下一次采样排空已打开的 inode。

async function sample(source, buffers) {
  const current = await leafStat(source.path)
  if (source.file) {
    const rotating = current && !sameFile(source.identity, current)
    // 缓冲仍对应旧 inode；先按同样的读取额度排空，再清掉分行和栈状态。
    await drainCurrent(source, buffers, !current || rotating)
    if (!rotating) return
    await closeGeneration(source)
  }
  if (!current) return
  await attach(source, current, sameFile(source.previous, current))
  await drainCurrent(source, buffers, false)
}

async function closeGeneration(source) {
  source.lines?.finish()
  const file = source.file
  source.file = undefined
  if (file) await file.close().catch(error => failed(source, error))
}

async function observeSource(plan, sink, [kind, target, path]) {
  const source = { kind, target, plan, sink }
  // 配置里的路径不是读权限。只接受本游戏工作目录或已锁 Prefix 内的固定文件名。
  if (!path || ![plan.files.prefix, plan.files.cwd].includes(dirname(path))) {
    gap(source, 'unsupportedPath')
    return source
  }
  try { source.dir = await open(dirname(path), flags | fs.O_DIRECTORY) }
  catch (error) { failed(source, error); return source }
  // 通过已打开的目录句柄定位叶子；替换父目录或者加入链接不改变读目标。
  source.path = `/proc/self/fd/${source.dir.fd}/${basename(path)}`
  await observeBaseline(source)
  return source
}

// 目录中既有文件不是本次结果；观察失败只能记录静态状态，不能读取目录列表。

async function observeBaseline(source) {
  // 启动前就固定旧 inode 和追加锚点，以便在首轮轮换时还能排空新增的旧尾部。
  try {
    source.previous = await leafStat(source.path)
    if (source.previous) await attach(source, source.previous, true)
  } catch (error) { if (error.code !== 'ENOENT') failed(source, error) }
}

async function poll(sources, buffers) {
  for (const source of sources) {
    try { await sample(source, buffers) }
    catch (error) { if (error.code !== 'ENOENT') failed(source, error) }
  }
}

async function finishSource(source) {
  await closeGeneration(source)
  await source.dir?.close().catch(error => failed(source, error))
  return source.issue ?? (source.collected ? 'collected' : 'notGenerated')
}

export async function redirectedFiles(plan, sink) {
  const sources = await Promise.all(outputs(plan).map(output => observeSource(plan, sink, output)))
  const readableSources = sources.filter(source => source.dir)
  if (!readableSources.length) return async () => collectStates(sources)
  const buffers = { bytes: Buffer.allocUnsafe(64 * 1024), scratch: Buffer.allocUnsafe(anchorSize) }
  let active
  // 串行轮询防止慢盘堆积异步请求；子进程标准管道独立于文件读取继续排空。
  const timer = setInterval(() => { active ??= poll(readableSources, buffers).finally(() => { active = undefined }) }, 250).unref()
  return async () => {
    clearInterval(timer)
    await active
    await poll(readableSources, buffers)
    return collectStates(sources)
  }
}

async function collectStates(sources) {
  // 收尾返回的只是不含路径的状态；标为缺口的来源也可能已提交部分证据。
  const states = {}
  for (const source of sources) states[source.kind] = await finishSource(source)
  return states
}
