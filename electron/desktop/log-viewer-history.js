// 两个面板共享实时脚本中的窗口生命周期；历史不改变实时游标。
const liveModeButton = document.getElementById('show-live-logs')
const historyModeButton = document.getElementById('show-log-history')
const historyPanel = document.getElementById('log-history')
const logSelect = document.getElementById('history-log-file')
const refreshButton = document.getElementById('refresh-log-history')
const historyStatus = document.getElementById('history-status')
const historySource = document.getElementById('history-log-source')
const historyLines = document.getElementById('history-log-lines')
const fileInput = document.getElementById('external-log-file')
const fileStatus = document.getElementById('external-log-status')
const fileSource = document.getElementById('external-log-source')
const filePreview = document.getElementById('external-log-preview')
const fileLimit = 256 * 1024
// 历史请求串行执行，本地文件可重选，因此使用独立的单调编号。
const readingHistory = Vue.ref(false)
let openedHistory = false, fileRequest = 0, dismissHistoryNotice, dismissFileNotice

document.getElementById('log-view-modes').setAttribute('aria-label', t('logViewer.history.modeGroup'))
// 同一组文案用于可见标题和辅助技术，不把翻译当作 HTML 插入。
for (const element of document.querySelectorAll('[data-i18n]')) {
  element.textContent = t(element.dataset.i18n)
}

function updateModeButton(button, active) {
  button.setAttribute('aria-pressed', String(active))
  button.classList.toggle('btn-active', active)
}

// 显示方式只改变面板可见性，不重建实时或历史节点。
function showMode(history) {
  if (livePanel.hidden === history) return
  setLiveHidden(history)
  historyPanel.hidden = !history
  // 当前政策说明随可见面板切换，实时接收状态保留在自己的区域。
  policyText.textContent = history ? t('logViewer.history.policy') : livePolicy
  updateModeButton(liveModeButton, !history)
  updateModeButton(historyModeButton, history)
}

async function refreshHistoryFiles() {
  const names = await bridge.logFiles()
  // 页面退出后，即使目录读取成功也不能重新填充下拉框。
  if (stopped) return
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
  if (stopped) return
  const name = logSelect.value
  if (!name) {
    historySource.textContent = historyLines.textContent = ''
    historyStatus.textContent = t('logViewer.history.noFiles')
    return
  }
  const lines = await bridge.logFile(name)
  if (stopped) return
  if (!Array.isArray(lines)) throw lines
  // 保存文件与实时视图都保留写者的规范行，不解析或重排正文。
  historySource.textContent = lines.length ? name : ''
  historyLines.textContent = lines.join('\n')
  historyStatus.textContent = lines.length ? '' : t('logViewer.history.noLines')
}

async function updateHistory(refresh) {
  if (readingHistory.value || stopped) return
  // 读取期间冻结目录选择，避免旧文件覆盖新选择的正文。
  readingHistory.value = logSelect.disabled = refreshButton.disabled = true
  historyStatus.textContent = t('logViewer.history.loading')
  try {
    if (refresh) await refreshHistoryFiles()
    await readHistory()
    if (stopped) return
    dismissHistoryNotice?.()
    dismissHistoryNotice = undefined
  } catch (cause) {
    if (stopped) return
    // 读取失败与空目录是不同状态；只保留宿主编号，不显示底层文件路径。
    historyStatus.textContent = ''
    dismissHistoryNotice?.()
    dismissHistoryNotice = notifyViewer('error', t('logViewer.history.savedMode'), {
      text: diagnosticNotice(t('logViewer.history.readFailed'), cause),
      action: { label: t('logViewer.history.retry'), run: () => updateHistory(refresh), disabled: () => readingHistory.value },
    })
  } finally {
    readingHistory.value = false
    if (!stopped) {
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
  const current = () => !stopped && ticket === fileRequest
  if (!file) {
    filePreview.hidden = true
    filePreview.textContent = fileSource.textContent = fileStatus.textContent = ''
    return
  }
  fileStatus.textContent = t('logViewer.history.loading')
  try {
    // 只读用户明确选择的文件尾部，不把本地路径或正文发送到主进程。
    const start = Math.max(0, file.size - fileLimit)
    const text = await file.slice(start).text()
    if (!current()) return
    // 手选文件可能包含任意标记或控制字符，始终按纯文本展示。
    fileSource.textContent = file.name
    filePreview.textContent = text || t('logViewer.history.fileEmpty')
    filePreview.hidden = false
    fileStatus.textContent = ''
    dismissFileNotice?.()
    dismissFileNotice = start
      ? notifyViewer('warning', t('logViewer.history.externalTitle'), t('logViewer.history.fileTruncated', { size: fileLimit / 1024 }))
      : undefined
  } catch {
    if (!current()) return
    // 只显示固定错误，避免 File API 的底层详情离开读取边界。
    fileStatus.textContent = ''
    dismissFileNotice?.()
    dismissFileNotice = notifyViewer('error', t('logViewer.history.externalTitle'), {
      text: t('logViewer.history.fileFailed'),
      action: { label: t('logViewer.history.retry'), run: previewLocalFile },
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
