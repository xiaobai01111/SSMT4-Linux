import { isAbsolute } from 'node:path'
import { authorizedFrame } from '../frame.mjs'
import { bindOperation } from '../request.mjs'

// 选择器和助手都可能在导航后才返回。只允许仍获授权的主文档使用一条绝对路径。
export function windowPaths(contents, page, openPath) {
  const current = event => !contents.isDestroyed?.() && authorizedFrame(contents, page, event)
  return {
    current,
    async choose(event, picker, kind) {
      const { canceled, filePaths } = await picker(kind)
      // 保留明确取消和未能交付的区别，调用者按各自的 IPC 协议响应。
      if (canceled) return null
      if (!current(event) || filePaths?.length === 0) return
      if (!Array.isArray(filePaths) || filePaths.length !== 1 || !validPath(filePaths[0]))
        throw new Error('系统选择器回执无效。')
      return filePaths[0]
    },
    async openApproved(event, path, notice) {
      if (!current(event)) return false
      if (!validPath(path)) throw new Error('原生路径回执无效。')
      // 系统调用失败时，页面只收到通道的错误标识，具体路径和原因留给诊断。
      try {
        const error = await openPath(path)
        if (error) throw new Error(error)
      } catch (cause) {
        throw Object.assign(new Error('系统打开路径失败。', { cause }), { notice })
      }
      return true
    },
  }
}

// 选择器与助手均返回本机路径，不能把相对位置或 URL 转送给系统。
function validPath(path) {
  return typeof path === 'string' && isAbsolute(path) && !path.includes('\0')
}

// 固定单选模式；渲染进程不能指定起始路径、其他对话框选项或 IPC 通道。
const unavailable = { status: 'unavailable' }

export function bindGamePathPicker(contents, page, chooseGamePath) {
  const paths = windowPaths(contents, page)
  bindOperation(contents, { page, channel: 'ssmt4:choose-game-path', denied: unavailable }, (event, ...args) => {
    if (args.length !== 1 || !['file', 'directory'].includes(args[0])) return unavailable
    return {
      module: 'game_library', event: 'choose_game_path', code: 'GAME_LIBRARY',
      skip: result => result === unavailable || result.status === 'canceled',
      // 原生异常只进日志，不把含有本机路径的系统错误传给页面。
      failure: 'GAME_PATH_SELECTION_FAILED',
      onFailure: reply => ({ ...unavailable, ...reply }),
      run: async () => {
        const path = await paths.choose(event, chooseGamePath, args[0])
        if (path === null) return { status: 'canceled' }
        return path ? { status: 'selected', path } : unavailable
      },
    }
  })
}
