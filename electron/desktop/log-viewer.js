const bridge = window.ssmt4LiveLogs
const limit = 256
function t(key, params) {
  if (!Object.hasOwn(bridge.messages, key)) return key
  const text = bridge.messages[key]
  return params ? text.replace(/\{([a-zA-Z]\w*)\}/g, (placeholder, name) =>
    Object.hasOwn(params, name) ? String(params[name]) : placeholder) : text
}

const title = t('logViewer.title')
const livePolicy = t('logViewer.live.policy', { limit })

const list = document.getElementById('live-log-events')
const viewport = document.getElementById('live-log-scroll')
const status = document.getElementById('live-log-status')
const countPill = document.getElementById('live-log-count')
const levelSelect = document.getElementById('live-log-level')
const filterInput = document.getElementById('live-log-filter')
const bottomButton = document.getElementById('live-log-bottom')
const clearButton = document.getElementById('live-log-clear')
const emptyBox = document.getElementById('live-log-empty')
const emptyText = document.getElementById('live-log-empty-text')
const livePanel = document.getElementById('live-logs')
const liveStatusGroup = document.getElementById('live-log-status-group')
const policyText = document.getElementById('live-log-policy')
let followLive = true

const levelOptions = ['', 'DEBUG', 'INFO', 'WARNING', 'ERROR']
// 只从固定格式的行首识别等级，正文里的同名词不会影响筛选。
const lineLevel = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3} (DEBUG|INFO|WARNING|ERROR) \[/

let stopped = false, timer, skipped = 0
let connectionText = t('logViewer.live.connecting'), dismissLiveError, dismissMissedNotice

function notifyViewer(type, title, body) {
  return globalThis.ssmt4Notify.show(ElementPlus.ElNotification, Vue, { type, title, body })
}

// 语言取自创建窗口时已保存的偏好，不依赖主应用页面。
document.documentElement.lang = bridge.language
document.title = document.getElementById('live-log-title').textContent = title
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
function setLiveHidden(hidden) {
  if (hidden) followLive = isAtBottom()
  livePanel.hidden = liveStatusGroup.hidden = hidden
  if (hidden) return
  if (followLive) viewport.scrollTop = viewport.scrollHeight
  updateScrollButton()
}

function rowMatches(row, wantedLevel, query) {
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
  for (const row of list.children) {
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

function appendEvents(lines) {
  if (!lines.length) return
  // 正在浏览旧行时保留滚动位置；只让已经贴底的视口跟随新增行。
  const atBottom = !livePanel.hidden && isAtBottom()
  const batch = document.createDocumentFragment()
  for (let index = Math.max(0, lines.length - limit); index < lines.length; index++) {
    const line = lines[index]
    const row = document.createElement('li')
    row.className = 'list-row'
    row.dataset.logEvent = ''
    row.dataset.level = lineLevel.exec(line)?.[1] ?? ''
    // 内容与终端和文件逐字一致，绝不能解释为标记。
    row.textContent = line
    batch.append(row)
  }
  list.append(batch)
  while (list.childElementCount > limit) list.removeChild(list.firstElementChild)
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

function applyPage(page) {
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

function diagnosticNotice(text, reply) {
  // 界面自己本地化正文，宿主只提供用于定位记录的诊断号。
  const id = reply?.operationId
  return /^[0-9a-f-]{36}$/i.test(id ?? '') ? t('logViewer.diagnosticNotice', { text, id }) : text
}

function showLiveError(text) {
  connectionText = t('logViewer.live.disconnected')
  // 持续失败只显示一次，保留这次故障的首个诊断号，直到自动重读成功。
  dismissLiveError ??= notifyViewer('error', title, { text, persistent: true })
}

function receivePage(page) {
  if (stopped) return
  if (page?.error) showLiveError(diagnosticNotice(t('logViewer.live.unavailable'), page))
  else if (page) {
    connectionText = ''
    dismissLiveError?.()
    dismissLiveError = undefined
    // 新写者首批日志可能带重置标记，应用后才能计算接收状态和遗漏统计。
    applyPage(page)
  } else {
    // 空回执表示宿主暂不可读，与查看器 IPC 被拒绝不同。
    connectionText = t('logViewer.live.connecting')
  }
  reportStatus()
  // 每次回执完成后再调度；空闲时降低轮询频率。
  timer = setTimeout(poll, page?.events?.length ? 100 : 300)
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

syncViewState()
reportStatus()
void poll()
