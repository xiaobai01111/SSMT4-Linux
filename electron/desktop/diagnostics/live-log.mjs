import { authorizedFrame } from '../../shared/ipc.mjs'
import { rateLimit } from '../../shared/diagnostic-input.mjs'
import { attachDiagnostics, operation } from '../../shared/operation.mjs'

const pageChannel = 'ssmt4:diagnostics:live-page'
const historyChannel = 'ssmt4:diagnostics:history'
const logName = /^\d{4}-\d{2}-\d{2}-\[[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[a-f0-9]{4}-[a-f0-9]{12}\](?:-([0-9]{10}))?\.log(?:\.gz)?(?![\s\S])/

function validLogName(name) {
  if (typeof name !== 'string' || name.length > 67) return false
  const match = logName.exec(name)
  const part = Number(match?.[1])
  return !!match && (match[1] === undefined || (part > 0 && part <= 0xffffffff))
}

async function startCursor(channel) {
  // 获取起点失败时不可回退到零，否则会把旧记录误作实时事件。
  try {
    const after = await channel.request('liveStart', {})
    if (Number.isSafeInteger(after) && after >= 0) return after
    return new Error('日志写入器返回了无效的实时起点。')
  } catch (cause) { return cause instanceof Error ? cause : new Error('无法取得实时日志起点。') }
}

export function bindLogViewer(contents, { page, writer }) {
  // 独立查看器使用同一个写者，但只暴露经过校验的实时和历史读取动作。
  attachDiagnostics(contents, writer)
  let current, livePending = false, historyPending = false, closed = false
  const allowLive = rateLimit(20)
  const allowHistory = rateLimit(20)
  const isAuthorized = event => !closed && authorizedFrame(contents, page, event)
  const unsubscribe = writer.onWriter(channel => {
    // 游标只属于当前写者。即使页面未加载，连接一发布就取高水位。
    current = channel && { channel, reset: true, start: startCursor(channel) }
  })
  contents.ipc.handle(pageChannel, async (event, ...args) => {
    const state = current
    // 查看器主帧没有自选来源或游标的权限，且只能有一个在途分页。
    if (args.length || !isAuthorized(event) || !state || livePending || !allowLive()) return null
    livePending = true
    const trace = operation(contents, { module: 'diagnostics', event: 'live_page', code: 'LOG_LIVE_READ' }, true)
    try {
      const after = state.after ?? await (state.start ??= startCursor(state.channel))
      state.start = undefined
      if (state !== current || !isAuthorized(event)) return null
      if (after instanceof Error) throw after
      // 分页失败时保留已取得的起点，重试不能跳过加载期间的事件。
      state.after = after
      const page = await state.channel.request('livePage', { after })
      // 旧连接的分页回执不能改写新连接的游标，也不能交给已导航的帧。
      if (state !== current || !isAuthorized(event)) return null
      if (!Number.isSafeInteger(page?.next) || page.next < after || !Number.isSafeInteger(page.skipped)
        || page.skipped < 0 || !Array.isArray(page.events)) throw new Error('日志写入器返回了无效的实时分页。')
      state.after = page.next
      const { reset } = state
      state.reset = false
      return trace.success({ ...page, reset })
    } catch (cause) {
      if (state !== current || !isAuthorized(event)) return null
      return trace.failure(cause, { message: 'logViewer.live.readFailed' })
    } finally {
      livePending = false
    }
  })
  contents.ipc.handle(historyChannel, async (event, action, ...args) => {
    if (!isAuthorized(event) || historyPending) return { ok: false }
    const [name] = args
    // 写者负责解析实际文件；渲染器只能传规范文件名，不能指定路径或读取范围。
    const list = action === 'logFiles' && !args.length
    const read = action === 'logFile' && args.length === 1 && validLogName(name)
    if ((!list && !read) || !allowHistory()) return { ok: false }
    historyPending = true
    const trace = operation(contents, { module: 'diagnostics', event: action, code: 'LOG_HISTORY_READ' })
    try {
      const value = await writer.request(action, list ? {} : { name })
      if (!isAuthorized(event)) return { ok: false }
      if (!Array.isArray(value) || !value.every(line => typeof line === 'string')) throw new Error('日志写入器返回了无效的历史记录。')
      return { ok: true, value }
    } catch (cause) {
      if (!isAuthorized(event)) return { ok: false }
      return trace.failure(cause, { message: 'logViewer.history.readFailed' })
    } finally {
      historyPending = false
    }
  })
  return async () => {
    closed = true
    const channel = current?.channel
    unsubscribe()
    current = undefined
    // 页面进程销毁后 Electron 自行回收该窗口的 IPC。
    if (!contents.isDestroyed()) {
      contents.ipc.removeHandler(pageChannel)
      contents.ipc.removeHandler(historyChannel)
    }
    // 在下一次打开取起点前先排入停止动作；传输已关闭时不用重连来停止。
    if (!channel) return
    try { await channel.request('liveStop', {}) }
    catch { return }
  }
}
