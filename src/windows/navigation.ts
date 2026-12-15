import type { WebContents } from 'electron'
import type { Report } from './contracts.ts'
import { shell } from 'electron'

// 仅由已校验请求来源和目标的桥接端口调用。系统文件管理器和浏览器共享主进程入口。
export const openPath = (path: string) => shell.openPath(path)
export const openExternal = (url: string) => shell.openExternal(url)

// 导航与服务器重定向只使用相同的主帧字段和取消能力。
interface Navigation {
  isMainFrame: boolean
  url: string
  preventDefault(): void
}

type IsLocal = (address: string) => boolean

function externalNavigation(event: Navigation, isLocal: IsLocal, report: Report) {
  if (!event.isMainFrame || isLocal(event.url)) return
  event.preventDefault()
  const link = URL.parse(event.url)
  // 关于页的文档交给系统浏览器；导航失败不改变当前日志所属文档。
  if (link?.origin === 'https://nuxt.com' && !link.username && !link.password) {
    openExternal(link.href).catch(error => report({ event: 'open_external_failed', code: 'ELECTRON_OPEN_EXTERNAL', message: '打开 Nuxt 文档失败' }, error))
  }
}

// 页面跳转和重定向使用同一规则，避免离开原有文档后保留其权限。
export function bindNavigation(contents: WebContents, isLocal: IsLocal, report: Report) {
  const guard = (event: Navigation) => externalNavigation(event, isLocal, report)
  contents.on('will-navigate', guard)
  contents.on('will-redirect', guard)
}
