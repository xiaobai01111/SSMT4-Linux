import { authorizedFrame } from '../shared/ipc.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'

// 固定单选模式；渲染进程不能指定起始路径、其他对话框选项或 IPC 通道。
const properties = new Map([['file', 'openFile'], ['directory', 'openDirectory']])
const unavailable = { status: 'unavailable' }

export function bindGamePathPicker(window, page, dialog) {
  const contents = window.webContents
  bindOperation(contents, { page, channel: 'ssmt4:choose-game-path', denied: unavailable }, (event, ...args) => {
    if (args.length !== 1) return unavailable
    const property = properties.get(args[0])
    if (!property) return unavailable
    return {
      module: 'game_library', event: 'choose_game_path', code: 'GAME_LIBRARY',
      skip: result => result === unavailable || result.status === 'canceled',
      // 原生异常只进日志，不把含有本机路径的系统错误传给页面。
      failure: '选择游戏路径失败。',
      onFailure: reply => ({ ...unavailable, ...reply }),
      run: async () => {
        const result = await dialog.showOpenDialog(window, { properties: [property] })
        if (result.canceled) return { status: 'canceled' }
        // 对话框打开期间窗口可能导航。只有原主帧仍获授权才交付用户确认的路径。
        if (!authorizedFrame(contents, page, event)) return unavailable
        if (!result.filePaths[0]) throw new Error('游戏路径选择器回执无效')
        return { status: 'selected', path: result.filePaths[0] }
      },
    }
  })
}
