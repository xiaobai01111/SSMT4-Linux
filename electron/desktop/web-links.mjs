import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'
import { webAddress } from '../../src/shared/web-address.ts'

export { webAddress }

export function bindWebLinks(contents, page, { open }) {
  contents.ipc.handle('ssmt4:open-web-link', async (event, value) => {
    // 离开应用文档的帧和子帧均不能借此调用系统协议处理器。
    if (!authorizedFrame(contents, page, event)) return false
    const address = webAddress(value)
    if (!address) return false
    try {
      await open(address)
      return true
    } catch (error) {
      // 系统未配置浏览器时，页面保留原地址和本次操作的诊断号。
      return operation(contents, { module: 'electron', event: 'web_link_failed', code: 'ELECTRON_WEB_LINK' })
        .failure(error, { message: '打开常用网址失败。' })
    }
  })
}
