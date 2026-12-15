import { gameRuntimeDefaults as runtime } from '../runtimeDeclarations.ts'
import { browserStorageSource } from './records.ts'
import { webAddress } from '../webAddress.ts'

// 窗口观测与离线维护使用同一份随应用发布的适配器，不拼接用户脚本。
export const desktopStorageSource = () => browserStorageSource(webAddress, runtime)

// 静态入口与每个开发端口各有自己的真实存储上下文，不能借 URL 哈希切换档案。
export function storageOrigin(page: string | URL) {
  const url = new URL(page)
  if (url.protocol === 'file:' && !url.hostname && !url.search && url.pathname.endsWith('/.output/public/index.html')) return 'file://'
  if (url.protocol === 'http:' && url.hostname === '127.0.0.1' && !url.username && !url.password
    && url.pathname === '/' && !url.search) return url.origin
  throw new Error('BROWSER_STORAGE_ORIGIN')
}
