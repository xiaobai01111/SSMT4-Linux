import type { BrowserWindow, Dialog } from 'electron'
import type { GamePathKind } from '../desktop/bridge.ts'

type ModSourceKind = 'import' | 'import-archive'

// 选择器只接受针对当前动作的固定选项，不直接转发页面上的对话框参数。
function chooseDirectory(dialog: Dialog, window: BrowserWindow) {
  return dialog.showOpenDialog(window, { properties: ['openDirectory'] })
}

function chooseGamePath(dialog: Dialog, window: BrowserWindow, kind: GamePathKind) {
  // 可执行文件和脚本不限扩展名，目录选择器与其余导入入口一致。
  return kind === 'directory' ? chooseDirectory(dialog, window) : dialog.showOpenDialog(window, { properties: ['openFile'] })
}

function chooseModSource(dialog: Dialog, window: BrowserWindow, kind: ModSourceKind) {
  if (kind === 'import') return chooseDirectory(dialog, window)
  return dialog.showOpenDialog(window, {
    properties: ['openFile'], filters: [{ name: 'ZIP / 7z / RAR5', extensions: ['zip', '7z', 'rar'] }],
  })
}

// 备份导出只能选择目录，文件名由宿主指定。导入只提供单个设置包。
function chooseSettingsPath(dialog: Dialog, window: BrowserWindow, exporting: boolean) {
  if (exporting) return chooseDirectory(dialog, window)
  return dialog.showOpenDialog(window, {
    properties: ['openFile'], filters: [{ name: 'SSMT4 TOML / JSON', extensions: ['toml', 'json'] }],
  })
}

// 主窗口只交付已绑定窗口和选项的回调，桥接层不持有通用对话框接口。
export function windowPickers(dialog: Dialog, window: BrowserWindow) {
  return {
    directory: () => chooseDirectory(dialog, window),
    gamePath: (kind: GamePathKind) => chooseGamePath(dialog, window, kind),
    modSource: (kind: ModSourceKind) => chooseModSource(dialog, window, kind),
    settings: (exporting: boolean) => chooseSettingsPath(dialog, window, exporting),
  }
}
