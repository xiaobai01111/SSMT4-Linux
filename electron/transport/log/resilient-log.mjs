import { openLogChannel } from './channel.mjs'

// 页面尚未提交的事件可以等首次投递；失去回执的事件绝不重放。
const retained = 64
const retryDelay = 2000
const levels = new Set(['INFO', 'DEBUG', 'TRACE', 'WARN', 'WARNING', 'ERROR', 'FATAL', 'CRITICAL'])

function unavailable() {
  return Object.assign(new Error('日志通道尚未就绪'), { captureKind: 'writerUnavailable', delivery: 'notSent' })
}

export async function resilientLog(connect, report) {
  let channel, opening, timer, waiting, closed = false, retry = false
  let gap = { notAccepted: 0, unconfirmed: 0 }
  const observers = new Set()

  // 只暂存通过主帧校验、尚未交给任何写者的页面事件，共享条数与等待期限。
  function firstWriter(count) {
    if (closed || (waiting?.count ?? 0) + count > retained) return
    waiting ??= { ...Promise.withResolvers(), count: 0, timer: setTimeout(() => releaseWaiting(), retryDelay * 2) }
    waiting.count += count
    return waiting.promise
  }
  function releaseWaiting(writer) {
    if (!waiting) return
    clearTimeout(waiting.timer)
    waiting.resolve(writer)
    waiting = undefined
  }
  // 实时订阅先划定新会话边界，再放行等待首次投递的记录。
  function publish(writer) {
    channel = writer
    for (const observe of observers) observe(channel)
    if (writer) releaseWaiting(writer)
  }
  // 写前失败和明确拒收可以计数；回执中断不能推断磁盘缺了哪些记录。
  function remember(error, event) {
    const refused = error?.delivery === 'notSent' || error?.delivery === 'confirmed'
    gap[refused ? 'notAccepted' : 'unconfirmed']++
    const level = levels.has(event.level) ? event.level : 'UNKNOWN'
    gap[level] = (gap[level] ?? 0) + 1
  }
  async function recovered(writer) {
    if (!gap.notAccepted && !gap.unconfirmed) return
    const counts = gap
    gap = { notAccepted: 0, unconfirmed: 0 }
    // 统一纯文本不渲染 fields；须把可核实的缺口与未确认的条数写进正文。
    const message = `日志通道恢复：确定未接收 ${counts.notAccepted} 条，交付未确认 ${counts.unconfirmed} 条；未重放这些记录`
    try { await writer.electron({ level: 'WARNING', module: 'ipc', event: 'logging_reconnected', message, fields: counts }) }
    catch {
      // 汇总也可能断线，只合并统计，不保留重放正文。
      for (const [key, count] of Object.entries(counts)) gap[key] = (gap[key] ?? 0) + count
    }
  }
  function disconnected() {
    if (closed) return
    publish(undefined)
    report()
    if (!timer) timer = setTimeout(() => { timer = undefined; void start() }, retryDelay)
  }
  function start() {
    if (opening || closed) return opening
    // fd 0 只能借一次。重连另起私有写者，不会将结果错误归入旧宿主会话。
    const next = retry
    retry = true
    opening = Promise.resolve().then(() => connect(next, disconnected)).then(async writer => {
      // 握手可能晚于窗口退出；此时不能发布新写者。
      if (closed) return writer.close()
      publish(writer)
      await recovered(writer)
    }).catch(disconnected).finally(() => { opening = undefined })
    return opening
  }
  function waitForPage(kind, value) {
    if (channel) return
    if (kind === 'send') return firstWriter(1)
    if (kind === 'batch') return firstWriter(value.length)
  }
  function recordFailure(error, value, batch) {
    if (closed) return
    if (batch) for (const event of value) remember(error, event)
    else remember(error, value)
  }
  async function submitEvent(kind, value, batch = false) {
    let writer = channel
    const ready = waitForPage(kind, value)
    if (ready) {
      // 时间来自宿主收到页面调用的时刻，而不是重连完成的时刻。
      const timestamp = new Date().toISOString()
      value = batch ? value.map(event => ({ ...event, timestamp })) : { ...value, timestamp }
      writer = await ready
    }
    try {
      if (!writer) throw unavailable()
      return batch ? await writer.request(kind, { events: value }) : await writer[kind](value)
    } catch (error) {
      recordFailure(error, value, batch)
      throw error
    }
  }
  // 目录维护或助手缺失不应阻止创建窗口。正常启动仍尽量向页面提供宿主会话号。
  let deadline
  try { await Promise.race([start(), new Promise(resolve => { deadline = setTimeout(resolve, 300) })]) }
  finally { clearTimeout(deadline) }
  return {
    get sessionId() { return channel?.sessionId },
    onWriter(observe) {
      observers.add(observe)
      observe(channel)
      return () => observers.delete(observe)
    },
    send: item => submitEvent('send', item), native: item => submitEvent('native', item), electron: item => submitEvent('electron', item),
    external: item => submitEvent('external', item),
    async request(action, args) {
      // 业务写者和控制命令不等重连，避免延长游戏退出或界面请求。
      if (action === 'batch' || action === 'externalBatch') return submitEvent(action, args.events, true)
      if (!channel) throw unavailable()
      return channel.request(action, args)
    },
    async close() {
      closed = true
      clearTimeout(timer)
      releaseWaiting()
      observers.clear()
      await channel?.close()
      // 握手可能尚未发布写者；继续等候它自行关闭，才能释放存储租约。
      await opening
    },
  }
}

// 首次握手借用宿主连接；之后的每次重连由传输层启动私有写者。
export function openDesktopLog(root, signal, reportFault) {
  return resilientLog((reconnect, onDisconnect) => openLogChannel(root, {
    signal, reconnect, onDisconnect,
  }), reportFault)
}
