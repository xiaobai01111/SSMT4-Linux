import { bindOperation } from '../shared/business-ipc.mjs'
import { webAddress } from '../../src/shared/web-address.ts'

export { webAddress }

export function bindWebLinks(contents, page, { open }) {
  // 离开应用文档的帧和子帧均不能借此调用系统协议处理器。
  bindOperation(contents, { page, channel: 'ssmt4:open-web-link', denied: false }, (_event, value) => {
    const address = webAddress(value)
    if (!address) return false
    // 系统未配置浏览器时，页面保留原地址和本次操作的诊断号。
    return {
      module: 'electron', event: 'web_link', code: 'ELECTRON_WEB_LINK', failure: '打开常用网址失败。',
      run: () => Promise.resolve(open(address)).then(() => true),
    }
  })
}
