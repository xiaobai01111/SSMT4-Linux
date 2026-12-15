import type { IpcFailure } from '../../desktop/bridge'
import type { Language } from '../../desktop/preferences'
import type { NotificationRequest, NotificationView } from '../../features/feedback/notifications'
import type { ElNotification } from 'element-plus/es/components/notification/index'

type LivePage = { events: string[], skipped: number, reset: boolean }
type PageReply = LivePage | IpcFailure | null
type HistoryReply = Promise<string[] | IpcFailure>

// 查看器在独立的页面中加载，只有日志预加载端口和本地发行版的两个渲染全局量。
declare const Vue: NotificationView
declare const ElementPlus: { ElNotification: typeof ElNotification }
declare const window: Window & {
  ssmt4LiveLogs: {
    language: Language
    messages: Record<string, string>
    page(): Promise<PageReply>
    logFiles(): HistoryReply
    logFile(name: string): HistoryReply
  }
}

const bridge = window.ssmt4LiveLogs
const limit = 256
function t(key: string, params?: Record<string, string | number>) {
  if (!Object.hasOwn(bridge.messages, key)) return key
  const text = bridge.messages[key] ?? key
  return params ? text.replace(/\{([a-zA-Z]\w*)\}/g, (placeholder, name: string) =>
    Object.hasOwn(params, name) ? String(params[name]) : placeholder) : text
}

// 两个面板共用固定标记。访问控件专属属性之前，先核对实际标签。
function viewerElement(id: string): HTMLElement
function viewerElement<K extends keyof HTMLElementTagNameMap>(id: string, tag: K): HTMLElementTagNameMap[K]
function viewerElement(id: string, tag?: string) {
  const node = document.getElementById(id)
  if (!node || (tag && node.tagName !== tag.toUpperCase())) throw new Error(id)
  return node
}

const title = t('logViewer.title')
const livePolicy = t('logViewer.live.policy', { limit })

const list = viewerElement('live-log-events', 'ol')
const viewport = viewerElement('live-log-scroll')
const status = viewerElement('live-log-status')
const countPill = viewerElement('live-log-count')
const levelSelect = viewerElement('live-log-level', 'select')
const filterInput = viewerElement('live-log-filter', 'input')
const bottomButton = viewerElement('live-log-bottom', 'button')
const clearButton = viewerElement('live-log-clear', 'button')
const emptyBox = viewerElement('live-log-empty')
const emptyText = viewerElement('live-log-empty-text')
const livePanel = viewerElement('live-logs')
const liveStatusGroup = viewerElement('live-log-status-group')
const policyText = viewerElement('live-log-policy')
let followLive = true

const levelOptions = ['', 'DEBUG', 'INFO', 'WARNING', 'ERROR']
// 只从固定格式的行首识别等级，正文里的同名词不会影响筛选。
const lineLevel = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3} (DEBUG|INFO|WARNING|ERROR) \[/

let stopped = false, skipped = 0
let timer: ReturnType<typeof setTimeout> | undefined
let connectionText = t('logViewer.live.connecting')
let dismissLiveError: (() => void) | undefined, dismissMissedNotice: (() => void) | undefined

function notifyViewer(type: NotificationRequest['type'], title: string, body: NotificationRequest['body']) {
  return globalThis.ssmt4Notify.show(ElementPlus.ElNotification, Vue, { type, title, body })
}

// 语言取自创建窗口时已保存的偏好，不依赖主应用页面。
document.documentElement.lang = bridge.language
document.title = viewerElement('live-log-title').textContent = title
policyText.textContent = livePolicy
levelSelect.setAttribute('aria-label', t('logViewer.live.levelAria'))
filterInput.placeholder = t('logViewer.live.searchPlaceholder')
filterInput.setAttribute('aria-label', t('logViewer.live.searchAria'))
bottomButton.textContent = t('logViewer.live.jumpBottom')
clearButton.textContent = t('logViewer.live.clear')

for (const value of levelOptions) {
  const option = document.createElement('option')
  option.value = value
  option.textContent = value || t('logViewer.live.allLevels')
  levelSelect.append(option)
}

function isAtBottom() {
  // 缩放存在小数像素，贴底判断不能要求完全相等。
  return viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= 2
}

function updateScrollButton() {
  const hidden = !list.childElementCount || isAtBottom()
  bottomButton.classList.toggle('is-hidden', hidden)
}

// 隐藏视口没有可靠的滚动范围；恢复时沿用隐藏前是否贴底的决定。
function setLiveHidden(hidden: boolean) {
  if (hidden) followLive = isAtBottom()
  livePanel.hidden = liveStatusGroup.hidden = hidden
  if (hidden) return
  if (followLive) viewport.scrollTop = viewport.scrollHeight
  updateScrollButton()
}

function rowMatches(row: HTMLLIElement, wantedLevel: string, query: string) {
  // 等级与文本是并列条件；不对用户输入执行正则表达式。
  if (wantedLevel && row.dataset.level !== wantedLevel) return false
  if (query && !row.textContent.toLowerCase().includes(query)) return false
  return true
}

function syncViewState() {
  const wantedLevel = levelSelect.value
  const query = filterInput.value.trim().toLowerCase()
  const total = list.childElementCount
  let visible = 0
  // 列表只接收 appendEvents 创建的 li，遍历时不复制子节点。
  for (const row of list.children as HTMLCollectionOf<HTMLLIElement>) {
    const shown = rowMatches(row, wantedLevel, query)
    row.classList.toggle('is-hidden', !shown)
    if (shown) visible++
  }
  // 启用筛选时显示命中数；清除筛选后恢复容量提示。
  const filtered = wantedLevel || query
  countPill.textContent = t('logViewer.live.count', { shown: filtered ? visible : total, total: filtered ? total : limit })
  // 即使筛掉全部行，也还有内容可供清空。
  clearButton.disabled = total === 0
  // 空结果须同时对视觉和辅助技术可见。
  emptyBox.classList.toggle('is-hidden', visible > 0)
  emptyBox.setAttribute('aria-hidden', String(visible > 0))
  if (visible === 0) emptyText.textContent = t(total > 0 ? 'logViewer.live.noMatch' : 'logViewer.live.waiting')
  updateScrollButton()
}

function appendEvents(lines: string[]) {
  if (!lines.length) return
  // 正在浏览旧行时保留滚动位置；只让已经贴底的视口跟随新增行。
  const atBottom = !livePanel.hidden && isAtBottom()
  const batch = document.createDocumentFragment()
  const visible = lines.length > limit ? lines.slice(-limit) : lines
  for (const line of visible) {
    const row = document.createElement('li')
    row.className = 'list-row'
    row.dataset.logEvent = ''
    row.dataset.level = lineLevel.exec(line)?.[1] ?? ''
    // 内容与终端和文件逐字一致，绝不能解释为标记。
    row.textContent = line
    batch.append(row)
  }
  list.append(batch)
  while (list.childElementCount > limit && list.firstElementChild) list.removeChild(list.firstElementChild)
  syncViewState()
  if (atBottom) {
    viewport.scrollTop = viewport.scrollHeight
    updateScrollButton()
  }
}

function resetLive() {
  list.replaceChildren()
  skipped = 0
  dismissMissedNotice?.()
  dismissMissedNotice = undefined
  syncViewState()
}

function applyPage(page: LivePage) {
  if (page.reset) resetLive()
  skipped += page.skipped
  appendEvents(page.events)
  if (page.skipped) {
    dismissMissedNotice?.()
    dismissMissedNotice = notifyViewer('warning', title, t('logViewer.live.missed', { count: skipped }))
  }
}

function reportStatus() {
  const text = connectionText || t(skipped || list.childElementCount ? 'logViewer.live.receiving' : 'logViewer.live.waiting')
  const summary = skipped ? t('logViewer.live.statusWithMissed', { status: text, missed: t('logViewer.live.missed', { count: skipped }) }) : text
  // 读屏器只播报真正的状态变化。
  if (status.textContent !== summary) status.textContent = summary
}

function diagnosticNotice(text: string, reply: unknown) {
  // 界面自己本地化正文，宿主只提供用于定位记录的诊断号。
  const id = reply && typeof reply === 'object' && 'operationId' in reply && reply.operationId
  return typeof id === 'string' && /^[0-9a-f-]{36}$/i.test(id) ? t('logViewer.diagnosticNotice', { text, id }) : text
}

function showLiveError(text: string) {
  connectionText = t('logViewer.live.disconnected')
  // 持续失败只显示一次，保留这次故障的首个诊断号，直到自动重读成功。
  dismissLiveError ??= notifyViewer('error', title, { text, persistent: true })
}

function receivePage(page: PageReply) {
  if (stopped) return
  let interval = 300
  if (page && 'error' in page) showLiveError(diagnosticNotice(t('logViewer.live.unavailable'), page))
  else if (page) {
    connectionText = ''
    dismissLiveError?.()
    dismissLiveError = undefined
    // 新写者首批日志可能带重置标记，应用后才能计算接收状态和遗漏统计。
    applyPage(page)
    if (page.events.length) interval = 100
  } else {
    // 空回执表示宿主暂不可读，与查看器 IPC 被拒绝不同。
    connectionText = t('logViewer.live.connecting')
  }
  reportStatus()
  // 每次回执完成后再调度；空闲时降低轮询频率。
  timer = setTimeout(poll, interval)
}

function poll() {
  return bridge.page().then(receivePage, () => {
    // 关闭期间的晚到回执与拒绝都不能改写查看器。
    // IPC 拒绝是终态，不展示异常原文，也不再轮询失效的窗口。
    if (stopped) return
    showLiveError(t('logViewer.live.unavailable'))
    reportStatus()
  })
}

levelSelect.addEventListener('change', syncViewState)
filterInput.addEventListener('input', syncViewState)
viewport.addEventListener('scroll', updateScrollButton, { passive: true })
bottomButton.addEventListener('click', () => {
  viewport.scrollTop = viewport.scrollHeight
  updateScrollButton()
})
clearButton.addEventListener('click', () => {
  list.replaceChildren()
  syncViewState()
  // 清空仅隐藏已交付的行；不能抹掉本窗口看到的遗漏。
  reportStatus()
})

// 已在传输中的请求也不能在页面退出后补写日志。
window.addEventListener('pagehide', () => {
  stopped = true
  clearTimeout(timer)
  dismissLiveError?.()
  dismissMissedNotice?.()
  list.replaceChildren()
}, { once: true })

// 历史脚本在此脚本之后运行；关闭状态每次读取，不能复制成初始化时的快照。
const liveViewer = {
  bridge, t, viewerElement, notifyViewer, diagnosticNotice, setLiveHidden, livePanel, policyText, livePolicy,
  ref: Vue.ref,
  get stopped() { return stopped },
}
export type LiveViewer = typeof liveViewer

syncViewState()
reportStatus()
void poll()
