const { contextBridge, ipcRenderer } = require('electron')

const messagesFlag = '--ssmt4-log-messages='
const encoded = process.argv.find(arg => arg.startsWith(messagesFlag))?.slice(messagesFlag.length)
const messages = encoded ? JSON.parse(decodeURIComponent(encoded)) : {}

async function history(...args) {
  // 失败回执只含错误标识及诊断号，不能把 Electron 捕获的内部异常送进页面。
  const reply = await ipcRenderer.invoke('ssmt4:diagnostics:history', ...args).catch(() => null)
  if (typeof reply?.error === 'string') return reply
  if (!reply?.ok) throw new Error('LOG_VIEWER_HISTORY_READ_FAILED')
  return reply.value
}

// 实时游标由宿主持有，历史只允许按规范名称读取。
contextBridge.exposeInMainWorld('ssmt4LiveLogs', {
  language: process.argv.includes('--ssmt4-log-language=en') ? 'en' : 'zh-CN',
  messages,
  page: () => ipcRenderer.invoke('ssmt4:diagnostics:live-page'),
  logFiles: () => history('logFiles'),
  logFile: name => history('logFile', name),
})
