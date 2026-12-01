import { cleanDiagnosticText, nativeEvent } from './native-events.mjs'

const maximum = 2048
const stackLine = /^\s+(?:at\s|File\s)|^\s*#\d+\s|^\s+\d+:\s0x/i
const wineFrame = /^(?:=>\d+|\s+\d+)\s+0x[\da-f]+\b/i

function textLine(line) {
  // 仅允许常见 SGR；零星编码错误保留替换符，大段坏编码则按二进制舍弃。
  return !/[\x00-\x08\x0b-\x0c\x0e-\x1a\x1c-\x1f]|\x1b(?!\[[0-9;:]*m)/u.test(line) && line.split('\uFFFD', 5).length < 5
}

function beginsWineStack(pending, line) {
  return pending?.event !== 'stack_reported' || (pending.stack && line.startsWith('=>0 '))
}

// 一个流保留一行及少量已识别的栈帧；超长行全部舍弃，不把后半段当新事件。
export function lineCapture(origin, sink, inspect) {
  const buffer = Buffer.allocUnsafe(maximum)
  let used = 0, oversize = false, skipping = false, terminal = false, pending, timer
  function publish() {
    if (pending) sink.record(pending)
    pending = undefined
  }
  function terminalBlock(line) {
    // OSC/DCS 控制串可能跨物理行，连同后续负载丢弃至终止符。
    if (!terminal && !/\x1b[\]P_X^]|[\u0090\u009d]/.test(line)) return false
    terminal = !/\x07|\x1b\\|\u009c/.test(line)
    return true
  }
  function inspectHeader(line, visible, terminated) {
    // 文件头部解析器区分已消费的头部与可交给普通分类器的正文。
    const event = inspect?.(line, visible, terminated)
    if (event === undefined) return false
    if (!visible) sink.drop()
    if (event) deliver(event)
    return true
  }
  function deliver(event) {
    if (sink.ready()) enqueue(event)
    else sink.drop()
  }
  function captureStack(line, visible, wine) {
    // 新的编号零与独立 Backtrace 属于当前来源，不附到相邻的异常或另一进程。
    if (wine && beginsWineStack(pending, line)) enqueue(nativeEvent('Backtrace:', origin))
    if (!sink.ready(line)) { sink.gap(); return }
    const frame = visible ? cleanDiagnosticText(line).trim() : ''
    appendStack(frame || '[DISCARDED]')
  }
  function completeLine(terminated = true) {
    if (skipping) { skipping = false; return }
    const line = buffer.toString('utf8', 0, used).replace(/\r$/, '')
    const visible = !terminalBlock(line) && textLine(line) && !oversize
    if (inspectHeader(line, visible, terminated)) return
    const wine = wineFrame.test(line)
    if (wine || (pending && stackLine.test(line))) return captureStack(line, visible, wine)
    captureOutput(line, visible)
  }
  function captureOutput(line, visible) {
    if (!visible || !sink.ready(line)) { publish(); sink.drop(); return }
    const event = nativeEvent(line, origin)
    if (event) enqueue(event)
    else publish()
  }
  function enqueue(event) {
    publish()
    pending = event
    // 低频来源不能等到下一条记录才可见；退出则立即发布最后一条。
    timer ??= setTimeout(() => { timer = undefined; publish() }, 75).unref()
  }
  function appendStack(message) {
    // 栈与起始事件共同发布，栈单独限额，不能用很多短行绕过单条预算。
    const stack = pending.stack ? pending.stack + '\n' + message : message
    if (Buffer.byteLength(stack) <= maximum) pending.stack = stack
    else sink.gap()
  }
  function takeSegment(bytes, start, end) {
    if (skipping) return
    // 保留有限的行头来识别被截长的栈帧；不把其余字节拼到下一行。
    const available = maximum - used
    if (end - start > available) oversize = true
    used += bytes.copy(buffer, used, start, Math.min(end, start + available))
  }
  function chunk(bytes) {
    // 下一个 LF 之前始终沿用同一字节缓冲；不能按 Node 分片边界解码 UTF-8。
    for (let start = 0; start < bytes.length;) {
      const lf = bytes.indexOf(10, start), end = lf === -1 ? bytes.length : lf
      takeSegment(bytes, start, end)
      if (lf === -1) return
      completeLine()
      used = 0; oversize = false; start = lf + 1
    }
  }
  return {
    chunk,
    finish() {
      if (used || oversize) completeLine(false)
      used = 0; oversize = false; skipping = false
      clearTimeout(timer); timer = undefined; publish()
    },
    // 无法证明缺字节前后的边界时，寻找下一次换行并废弃正在识别的头部。
    skip(aligned = false) {
      used = 0; oversize = false; skipping = !aligned; inspect = undefined; publish()
    },
  }
}
