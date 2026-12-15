const { ipcRenderer } = require('electron')

// 只从主进程的启动参数接收公开摘要，不从用户档案读取。
const flag = '--ssmt4-rescue-view='
const argument = process.argv.find(arg => arg.startsWith(flag)).slice(flag.length)
const { language, labels, diagnostic } = JSON.parse(decodeURIComponent(argument))
const portable = (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', ...args).then(reply => reply?.value, () => null)

// 此分区不开通导出、还原或通用 IPC；接口仅供同一隔离世界的窗口脚本使用。
globalThis.ssmt4Rescue = {
  language, labels, diagnostic,
  retry: () => ipcRenderer.invoke('ssmt4:startup-rescue:retry').catch(() => false),
  choosePackage: () => portable('choose'),
  verifyPackage: (candidate, code) => portable('verify', candidate, code),
  discardPackage: candidate => portable('discard', candidate),
}
