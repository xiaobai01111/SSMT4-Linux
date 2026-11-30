// 断管后不重放未确认的原文：宿主可能已经成功写入。
const retained = 64
const severe = new Set(['ERROR', 'CRITICAL', 'FATAL'])

export async function resilientLog(connect, report) {
  let channel, opening, timer, closed = false, retry = false, lost = 0
  const buffered = []
  const observers = new Set()

  // 订阅者接收写者对象而非可跨换线误用的游标，发布时立即建立各自的边界。
  function publish(writer) {
    channel = writer
    for (const observe of observers) observe(channel)
  }
  function remember(level) {
    if (buffered.length === retained) {
      lost++
      const candidate = severe.has(level) ? buffered.findIndex(item => !severe.has(item)) : -1
      if (candidate < 0) return
      buffered.splice(candidate, 1)
    }
    // 只缓存协议内的严重度，不在 Electron 内复制消息、堆栈、任意字段或凭据。
    buffered.push(['INFO','DEBUG','TRACE','WARN','WARNING','ERROR','FATAL','CRITICAL'].includes(level) ? level : 'UNKNOWN')
  }
  async function recovered(writer) {
    if (!buffered.length && !lost) return
    const batch = buffered.splice(0), dropped = lost
    lost = 0
    // 摘出当前批次再等待 ACK，期间新到的记录留给下一次恢复。
    const counts = {}
    for (const level of batch) counts[level] = (counts[level] ?? 0) + 1
    await writer.electron({ level: 'WARN', module: 'ipc', event: 'logging_reconnected', message: '日志通道恢复，断线期间仅保留等级统计', fields: { ...counts, dropped } })
      // 汇总本身未确认时只累计丢失总数，不把旧事件塞回有界缓冲。
      .catch(() => { lost += batch.length + dropped })
  }
  function disconnected() {
    if (closed) return
    publish(undefined)
    report()
    if (!timer) timer = setTimeout(() => { timer = undefined; void start() }, 2000)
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
  function activeWriter() {
    if (!channel) throw Object.assign(new Error('日志通道尚未就绪'), { captureKind: 'writerUnavailable' })
    return channel
  }
  async function submitEvent(kind, value) {
    try {
      return await activeWriter()[kind](value)
    } catch (error) {
      if (!closed) remember(value.level)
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
      try {
        return await activeWriter().request(action, args)
      } catch (error) {
        // 控制帧本身不是日志；失败批次按各条事件的级别参与断线统计。
        if (!closed && action === 'batch') for (const event of args.events) remember(event.level)
        throw error
      }
    },
    async close() {
      closed = true
      clearTimeout(timer)
      observers.clear()
      await channel?.close()
      // 握手可能尚未发布写者；继续等候它自行关闭，才能释放存储租约。
      await opening
    },
  }
}
