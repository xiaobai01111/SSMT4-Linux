import { bindGameProfiles } from './game-profiles.mjs'
import { bindGamePathPicker } from './paths.mjs'
import { bindHomeGames, bindResourceCheck } from './resources.mjs'
import { bindModManagement } from './mod-management.mjs'
import { bindVersions } from './versions.mjs'
import { authorizedFrame } from '../frame.mjs'
import { serveMedia } from '../../transport/media.mjs'

export const gameMediaScheme = 'ssmt4-game-media'
const resourceTypes = new Set(['image', 'media'])

export function bindGameMedia(contents, page, root = process.cwd()) {
  const { protocol, webRequest } = contents.session
  const filter = { urls: [gameMediaScheme + '://*/*'] }
  // 协议回调没有帧身份。在请求进入协议前只放行本窗口主文档的图片和视频。
  webRequest.onBeforeRequest(filter, (details, callback) => {
    const { webContents: sender, frame: senderFrame, resourceType } = details
    const allowed = resourceTypes.has(resourceType) && authorizedFrame(contents, page, { sender, senderFrame })
    callback({ cancel: !allowed })
  })
  protocol.handle(gameMediaScheme, request => serveMedia(contents, request, root))
  // 协议和请求监听器绑定在 session 上，需要在窗口销毁时显式解绑。
  contents.once('destroyed', () => {
    protocol.unhandle(gameMediaScheme)
    webRequest.onBeforeRequest(filter, null)
  })
}

// 加载页面之前注册全部库权限，确保首次 IPC 也经过窗口和来源校验。
export function bindDesktopLibrary(contents, page, { root, openPath, writer, operations, pickers, displaySize, browserContext }) {
  bindGamePathPicker(contents, page, pickers.gamePath)
  bindGameProfiles(contents, page, { displaySize, root, writer, openPath })
  bindGameMedia(contents, page, root)
  bindHomeGames(contents, page, { root, log: operations('game_library') })
  // Mod 目录选择仅携带本轮握手档案，版本库另接其有界目录选择器。
  bindModManagement(contents, page, { root, openPath, browserContext, chooseModSource: pickers.modSource })
  bindVersions(contents, page, { root, choose: pickers.directory })
  bindResourceCheck(contents, page, { log: operations('resource_update'), root, openConfig: openPath })
}
