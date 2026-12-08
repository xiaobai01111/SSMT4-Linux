import { constants as os, release } from 'node:os'
import { readFile } from 'node:fs/promises'
import { launchSnapshot, programName } from './launch-snapshot.mjs'
import { lineCapture } from './line-capture.mjs'
import { nativeSettings } from './native-settings.mjs'
import { captureRawOutput } from './raw-output.mjs'
import { redirectedFiles } from './redirected-files.mjs'
import { hidden } from './public-values.mjs'

const priorityText = /(?:\berr(?:or)?\b|\bfatal\b|VK_ERROR_DEVICE_LOST|wine: Unhandled)/i
const severe = new Set(['ERROR', 'FATAL'])

// Node 写入背压只影响诊断行；固定数量的生命周期帧不与普通行争夺额度。
class FrameTransport {
  blocked = false
  lost = false
  records = 0
  discarded = 0
  incomplete = false
  window = 0
  accepted = 0
  priority = 0

  // 同一个传输实例同时服务于管道和受管文件，避免它们分别耗完一份配额。
  constructor(output, isPrivate) {
    this.output = output
    this.isPrivate = isPrivate
    output.on('error', () => { this.lost = true })
    output.on('drain', () => { this.blocked = false })
  }

  writeFrame(frame) {
    if (this.lost || this.output.destroyed) return false
    // 正常 pipe 异步报告 EPIPE，已关闭的写端也可能同步抛错。两种都停止投递。
    try { this.blocked = !this.output.write(JSON.stringify(frame) + '\n'); return true }
    catch { this.lost = true; return false }
  }

  finish(fields, emit = frame => this.writeFrame(frame)) {
    // 缺口可能跨任意字节或任意条数，不能拿来冒充一条已计数的记录。
    emit({ kind: 'counts', records: this.records, discarded: this.discarded, incomplete: this.incomplete || this.lost, ...fields })
  }

  drop() { this.discarded++ }
  gap() { this.incomplete = true }

  resetWindow() {
    const second = Math.floor(performance.now() / 1000)
    if (second === this.window) return
    this.window = second
    this.accepted = 0
    this.priority = 0
  }

  queueHasSpace() { return this.output.writableLength < 128 * 1024 }

  ready(line = '') {
    if (this.lost) return false
    this.resetWindow()
    if (!this.blocked && this.accepted++ < 2240) return true
    // 洪峰保留 160 个识别严重事件的机会；管道缓存仍有硬上限。
    if (this.priority >= 160 || !this.queueHasSpace() || !priorityText.test(line)) return false
    this.priority++
    return true
  }

  record(event) {
    // 文本预筛可能将普通行当成严重行；背压时只让正式分类的严重事件通过。
    if (this.blocked && !(severe.has(event.level) && this.queueHasSpace())) return this.drop()
    if (this.writeFrame({ kind: 'record', event })) this.records++
    else this.drop()
  }
}

async function captureInputs(plan, settings, output) {
  const capture = settings.captureOutputs !== false
  // 配置探测与文件采集彼此独立；其中一个失败不应打断游戏的原始启动过程。
  const native = capture ? await nativeSettings(plan, settings).catch(() => ({ env: plan.env, fields: { nativeSettingsUnavailable: true } }))
    : { env: plan.env, fields: { captureUnavailable: true } }
  const snapshot = launchSnapshot(plan, native.env, native.fields.requested ?? [])
  const sink = new FrameTransport(output, snapshot.isPrivate)
  // 受管文件和快照使用同一个最终环境，不能回退到启动前的旧值。
  const tail = capture ? await redirectedFiles({ ...plan, env: native.env }, sink).catch(() => { sink.gap() }) : undefined
  return { capture, native, sink, tail, snapshot }
}

function graphicsFields({ files, config }, env, isPrivate) {
  const fields = { protonDirectoryName: programName(files.proton, isPrivate), stagedProton: env.PROTONPATH !== files.proton }
  const disabled = config.runtime.dxvk.version === 'disabled'
  // 这是启动选择而不是加载证据；部分架构可能仍使用 Proton 自带 DLL。
  for (const kind of ['dxvk', 'vkd3d']) {
    const selection = files.graphics[kind]?.version
    fields[kind + 'Mode'] = disabled || config.runtime[kind].version === 'disabled'
      || (kind === 'vkd3d' && config.runtime.proton.disableD3d12) ? 'disabled'
      : files.graphics[kind] ? 'selected' : 'bundled'
    if (selection) fields[kind + 'Selection'] = isPrivate(selection) ? hidden : selection
  }
  return fields
}

function prefixKind({ files, config }) {
  if (!files.prefix) return 'none'
  return !files.entryInPrefix && config.launch.prefix ? 'custom' : 'managed'
}

function launchFields(plan, { native, snapshot }, target) {
  const { isPrivate } = snapshot
  const kernel = release()
  const fields = { ...native.fields, runtime: plan.config.runtime.mode, kernelRelease: isPrivate(kernel) ? hidden : kernel, architecture: process.arch,
    executableName: programName(plan.files.executable, isPrivate),
    argumentCount: plan.command.length - 1, customEnvironmentCount: plan.config.launch.env.length,
    prefixKind: prefixKind(plan),
    // 有包装器时 PID 仅指向实际 spawn 的命令，不代表容器内 Win32 游戏进程。
    commandRole: plan.commandRole }
  if (fields.protonBuild && isPrivate(fields.protonBuild)) delete fields.protonBuild
  if (plan.proton) Object.assign(fields, graphicsFields(plan, native.env, isPrivate))
  if (target?.version && (plan.files.entryInPrefix || !plan.config.launch.executable)) {
    fields.applicationVersion = isPrivate(target.version) ? hidden : target.version
  }
  return fields
}

class ChildOutput {
  sourceLines = new Map()

  // 每个来源单独组行和堆栈，绝不因交错到达而拼接两个来源。
  attach(child, sink, raw) {
    for (const source of ['stdout', 'stderr']) {
      const lines = lineCapture('application.' + source, sink)
      const tap = raw?.[source]
      if (tap) {
        const chunk = lines.chunk
        lines.chunk = bytes => { tap.append(bytes); chunk(bytes) }
      }
      child[source].on('data', lines.chunk)
      this.sourceLines.set(source, lines)
    }
  }

  finish(child) {
    for (const [key, lines] of this.sourceLines) {
      child?.[key]?.off('data', lines.chunk)
      lines.finish()
    }
  }
}

// 配置仅来自 Rust 的实际启动请求；游戏和脚本没有此协议流的写端。
export async function diagnostics(plan, settings, target = null, output = process.stdout, deferCounts = false) {
  const inputs = await captureInputs(plan, settings, output)
  const { capture, native, sink, tail, snapshot } = inputs
  const fields = launchFields(plan, inputs, target)
  const raw = settings.rawOutput && await captureRawOutput(settings.rawOutput).catch(() => undefined)
  const streams = new ChildOutput()
  const sample = capture && ['TRACE', 'DEBUG'].includes(settings['application.resource'])
  let resourceTimer, counts
  function sendCounts(emit) {
    // 采集器可将终帧交给外层，以便排在后置脚本的阶段报告之后。
    if (counts) sink.finish(counts, emit)
    counts = undefined
  }
  return {
    env: native.env,
    start(pid) {
      sink.writeFrame({ kind: 'start', pid, fields })
      // 启动页紧随可信 PID 帧，普通输出只能在这一边界后进入 Rust。
      for (const event of snapshot.events()) sink.writeFrame({ kind: 'launch', event })
      if (sample) resourceTimer = resources(pid, sink)
    },
    attach(child) {
      if (capture) streams.attach(child, sink, raw)
      else child.stdout.resume()
    },
    exit(code, signal, reason) {
      clearInterval(resourceTimer)
      // 仅保留系统退出的信号编号，不把 stderr 类别写为崩溃根因。
      sink.writeFrame({ kind: 'exit', code, signal: os.signals[signal] ?? null, reason })
    },
    async finish(child, pipeEof) {
      clearInterval(resourceTimer)
      // 先交付所有尾行，最后的计数才包含关闭时发生的舍弃。
      streams.finish(child)
      const rawDone = raw?.finish(pipeEof)
      const sources = await tail?.().catch(() => { sink.gap() })
      const rawOutput = raw ? await rawDone : settings.rawOutput && { truncated: false, incomplete: true }
      counts = { sources, pipeEof, rawOutput }
      if (!deferCounts) sendCounts()
    },
    counts: sendCounts,
  }
}

function resources(pid, sink) {
  let busy = false
  return setInterval(async () => {
    if (busy || !sink.ready()) return
    busy = true
    try {
      // 只读当前监督的 PID，不枚举系统进程。/proc/status 中只提取数值，不转发原文。
      const text = await readFile(`/proc/${pid}/status`, 'utf8')
      const rss = /^VmRSS:\s+(\d+) kB$/m.exec(text), threads = /^Threads:\s+(\d+)$/m.exec(text)
      if (threads) sink.record({ module: 'application.resource', event: 'process_sample', level: 'DEBUG',
        processId: pid, message: '游戏命令资源采样', fields: { threads: Number(threads[1]), ...(rss && { residentKiB: Number(rss[1]) }) } })
    } catch (error) {
      // 短命进程已退出不是采样丢失；权限或 procfs 故障才计入缺口。
      if (error.code !== 'ENOENT') sink.gap()
    } finally { busy = false }
  }, 2000).unref()
}
