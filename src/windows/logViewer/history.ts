import type { LiveViewer } from './live'

// 经典脚本按页面声明顺序共享词法作用域，类型依赖不会在加载时再次执行实时脚本。
declare const liveViewer: LiveViewer
const historyElement = liveViewer.viewerElement
// 两个面板共享实时脚本中的窗口生命周期；历史不改变实时游标。
const liveModeButton = historyElement('show-live-logs', 'button')
const historyModeButton = historyElement('show-log-history', 'button')
const historyPanel = historyElement('log-history')
const logSelect = historyElement('history-log-file', 'select')
const refreshButton = historyElement('refresh-log-history', 'button')
const historyStatus = historyElement('history-status')
const historySource = historyElement('history-log-source')
const historyLines = historyElement('history-log-lines')
const fileInput = historyElement('external-log-file', 'input')
const fileStatus = historyElement('external-log-status')
const fileSource = historyElement('external-log-source')
const filePreview = historyElement('external-log-preview')
const fileLimit = 256 * 1024
// 历史请求串行执行，本地文件可重选，因此使用独立的单调编号。
const readingHistory = liveViewer.ref(false)
let openedHistory = false, fileRequest = 0
let dismissHistoryNotice: (() => void) | undefined, dismissFileNotice: (() => void) | undefined

historyElement('log-view-modes').setAttribute('aria-label', liveViewer.t('logViewer.history.modeGroup'))
// 同一组文案用于可见标题和辅助技术，不把翻译当作 HTML 插入。
for (const element of document.querySelectorAll<HTMLElement>('[data-i18n]')) {
  const key = element.dataset.i18n
  if (key) element.textContent = liveViewer.t(key)
}

function updateModeButton(button: HTMLButtonElement, active: boolean) {
  button.setAttribute('aria-pressed', String(active))
  button.classList.toggle('btn-active', active)
}

// 显示方式只改变面板可见性，不重建实时或历史节点。
function showMode(history: boolean) {
  if (liveViewer.livePanel.hidden === history) return
  liveViewer.setLiveHidden(history)
  historyPanel.hidden = !history
  // 当前政策说明随可见面板切换，实时接收状态保留在自己的区域。
  liveViewer.policyText.textContent = history ? liveViewer.t('logViewer.history.policy') : liveViewer.livePolicy
  updateModeButton(liveModeButton, !history)
  updateModeButton(historyModeButton, history)
}

async function refreshHistoryFiles() {
  const names = await liveViewer.bridge.logFiles()
  // 页面退出后，即使目录读取成功也不能重新填充下拉框。
  if (liveViewer.stopped) return
  if (!Array.isArray(names)) throw names
  // 保留仍存在的选择；若写者已移除文件，改选它返回的第一项。
  const selected = names.includes(logSelect.value) ? logSelect.value : names[0] ?? ''
  logSelect.replaceChildren(...names.map(name => {
    const option = document.createElement('option')
    option.value = option.textContent = name
    return option
  }))
  logSelect.value = selected
}

async function readHistory() {
  // 刷新目录期间可能已经关窗，不能再发起正文读取。
  if (liveViewer.stopped) return
  const name = logSelect.value
  if (!name) {
    historySource.textContent = historyLines.textContent = ''
    historyStatus.textContent = liveViewer.t('logViewer.history.noFiles')
    return
  }
  const lines = await liveViewer.bridge.logFile(name)
  if (liveViewer.stopped) return
  if (!Array.isArray(lines)) throw lines
  // 保存文件与实时视图都保留写者的规范行，不解析或重排正文。
  historySource.textContent = lines.length ? name : ''
  historyLines.textContent = lines.join('\n')
  historyStatus.textContent = lines.length ? '' : liveViewer.t('logViewer.history.noLines')
}

async function updateHistory(refresh: boolean) {
  if (readingHistory.value || liveViewer.stopped) return
  // 读取期间冻结目录选择，避免旧文件覆盖新选择的正文。
  readingHistory.value = logSelect.disabled = refreshButton.disabled = true
  historyStatus.textContent = liveViewer.t('logViewer.history.loading')
  try {
    if (refresh) await refreshHistoryFiles()
    await readHistory()
    if (liveViewer.stopped) return
    dismissHistoryNotice?.()
    dismissHistoryNotice = undefined
  } catch (cause) {
    if (liveViewer.stopped) return
    // 读取失败与空目录是不同状态；只保留宿主编号，不显示底层文件路径。
    historyStatus.textContent = ''
    dismissHistoryNotice?.()
    dismissHistoryNotice = liveViewer.notifyViewer('error', liveViewer.t('logViewer.history.savedMode'), {
      text: liveViewer.diagnosticNotice(liveViewer.t('logViewer.history.readFailed'), cause),
      action: { label: liveViewer.t('logViewer.history.retry'), run: () => updateHistory(refresh), disabled: () => readingHistory.value },
    })
  } finally {
    readingHistory.value = false
    if (!liveViewer.stopped) {
      // 即使目录不存在或读取失败，也可手动重试。
      refreshButton.disabled = false
      logSelect.disabled = !logSelect.value
    }
  }
}

async function previewLocalFile() {
  const file = fileInput.files?.[0]
  // 清空选择也使此前的读取失效，不能在稍后重新显示旧文件。
  const ticket = ++fileRequest
  const current = () => !liveViewer.stopped && ticket === fileRequest
  if (!file) {
    filePreview.hidden = true
    filePreview.textContent = fileSource.textContent = fileStatus.textContent = ''
    return
  }
  fileStatus.textContent = liveViewer.t('logViewer.history.loading')
  try {
    // 只读用户明确选择的文件尾部，不把本地路径或正文发送到主进程。
    const start = Math.max(0, file.size - fileLimit)
    const text = await file.slice(start).text()
    if (!current()) return
    // 手选文件可能包含任意标记或控制字符，始终按纯文本展示。
    fileSource.textContent = file.name
    filePreview.textContent = text || liveViewer.t('logViewer.history.fileEmpty')
    filePreview.hidden = false
    fileStatus.textContent = ''
    dismissFileNotice?.()
    dismissFileNotice = start
      ? liveViewer.notifyViewer('warning', liveViewer.t('logViewer.history.externalTitle'), liveViewer.t('logViewer.history.fileTruncated', { size: fileLimit / 1024 }))
      : undefined
  } catch {
    if (!current()) return
    // 只显示固定错误，避免 File API 的底层详情离开读取边界。
    fileStatus.textContent = ''
    dismissFileNotice?.()
    dismissFileNotice = liveViewer.notifyViewer('error', liveViewer.t('logViewer.history.externalTitle'), {
      text: liveViewer.t('logViewer.history.fileFailed'),
      action: { label: liveViewer.t('logViewer.history.retry'), run: previewLocalFile },
    })
  }
}

liveModeButton.addEventListener('click', () => showMode(false))
historyModeButton.addEventListener('click', () => {
  showMode(true)
  // 首次进入时才列出文件；切换视图不丢失浏览位置和文件选择。
  if (!openedHistory) {
    openedHistory = true
    void updateHistory(true)
  }
})
logSelect.addEventListener('change', () => { void updateHistory(false) })
refreshButton.addEventListener('click', () => { void updateHistory(true) })
fileInput.addEventListener('change', () => {
  dismissFileNotice?.()
  dismissFileNotice = undefined
  void previewLocalFile()
})
window.addEventListener('pagehide', () => {
  dismissHistoryNotice?.()
  dismissFileNotice?.()
}, { once: true })
