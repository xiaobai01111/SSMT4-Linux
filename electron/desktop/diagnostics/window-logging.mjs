import { publicLogSource } from '../../../src/shared/log-fields.ts'
import { bindLogging, sameDocument } from '../../shared/ipc.mjs'
import { bindWebLinks } from '../web-links.mjs'
import { rateLimit } from '../../shared/diagnostic-input.mjs'

function externalNavigation(event, page, { open, report }) {
  if (!event.isMainFrame || sameDocument(event.url, page)) return
  event.preventDefault()
  const link = URL.parse(event.url)
  // 关于页的文档交给系统浏览器；导航失败不改变当前日志所属文档。
  if (link?.origin === 'https://nuxt.com' && !link.username && !link.password) {
    open(link.href).catch(error => report({ event: 'open_external_failed', code: 'ELECTRON_OPEN_EXTERNAL', message: '打开 Nuxt 文档失败' }, error))
  }
}

const consoleLevels = { warning:'WARNING', error:'ERROR' }

function observeRenderer(contents, page, handlers) {
  // 高频 Chromium 控制台输出不得挤占页面显式提交的日志额度。
  const allowed = rateLimit(128)
  contents.on('console-message', async details => {
    const level = consoleLevels[details.level]
    if (!level || details.frame !== contents.mainFrame || !sameDocument(details.frame?.url, page) || !allowed()) return
    // 超长文本整段替换，避免把残缺诊断误当成完整消息。
    const text = details.message.length > 8192 ? '…[已截断]' : details.message
    // $log 的本地后备行已有独立故障统计，不能把它当成新的 Chromium 原始事件。
    if (/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3} (?:WARNING|ERROR) \[frontend\] /.test(text)) return
    try {
      await handlers.logger.send({
        level, nativeLevel: details.level, module: 'nuxt',
        target: 'frontend.render', event: 'console_message', message: text || '空控制台消息',
        processId: contents.getOSProcessId(),
        file: publicLogSource(details.sourceId), line: details.lineNumber > 0 ? details.lineNumber : undefined,
      })
    } catch {
      // 计数由写者维护；固定的本地提示不能再次依赖同一个失败的写入通道。
      if (!handlers.quitting()) handlers.reportTransportFault()
    }
  })
  contents.on('preload-error', (_event, _path, error) => {
    void handlers.report({ target:'electron.preload', event:'preload_error', code:'ELECTRON_PRELOAD', message:'预加载脚本执行失败' },error)
  })
}

export function bindWindowDiagnostics(contents, page, handlers) {
  // 主帧先取得本次日志会话，再接收页面操作；两个窗口不会共用轮询错误缓存。
  bindLogging(contents, page, handlers.logger)
  observeRenderer(contents, page, handlers)
  bindWebLinks(contents, page, { open: handlers.open })
  contents.on('render-process-gone', (_event, { reason, exitCode }) => {
    // 正常关窗也会结束 Chromium 进程；只有运行中崩溃才用失败状态结束会话。
    if (reason === 'clean-exit' || (handlers.quitting() && reason === 'killed')) return
    const crash = ['crashed', 'oom'].includes(reason)
    handlers.fail({ event: crash ? 'renderer_crash' : 'renderer_gone', target: crash ? 'electron.crash' : 'electron.lifecycle', code: 'ELECTRON_RENDERER_GONE', message: '页面渲染进程异常退出' },
      new Error('reason=' + reason + ', exitCode=' + exitCode))
  })
  for (const name of ['will-navigate', 'will-redirect']) {
    contents.on(name, event => externalNavigation(event, page, handlers))
  }
}
