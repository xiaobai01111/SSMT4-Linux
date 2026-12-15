import { bindLogStoragePolicy, bindOpenLogViewer } from './settings.mjs'
import { publicLogSource, textLimits } from '../../../src/shared/logFields.ts'
import { authorizedFrame, boundedObject, rateLimit, sameDocument } from '../frame.mjs'
import { isRendererLevel } from '../../transport/log/log-wire.mjs'
import { attachDiagnostics } from '../../transport/log/operation.mjs'

// 页面只能向宿主提交有界的原始值。会话、来源和时间由宿主生成。
const required = ['module', 'event', 'message']
const fields = new Set(['level', 'line', 'durationMs', 'tags', 'fields', ...Object.keys(textLimits)])

function validText(entry) {
  return Object.entries(textLimits).every(([name, limit]) => {
    const value = entry[name]
    return value === undefined || (typeof value === 'string' && value.length <= limit)
  })
}

function validNumbers(entry) {
  // JSON 会改写非有限数字。耗时和行号必须能够无损传给 Rust。
  const { line, durationMs } = entry
  return (line === undefined || (Number.isSafeInteger(line) && line > 0 && line <= 0xffffffff))
    && (durationMs === undefined || (Number.isSafeInteger(durationMs) && durationMs >= 0))
}

export function validateEntry(entry) {
  // IPC 克隆后的事件须为普通对象。拒绝数组、额外字段和空必填文本。
  if (!entry || Object.getPrototypeOf(entry) !== Object.prototype || !isRendererLevel(entry.level)) return false
  if (entry.target !== undefined && !(typeof entry.target === 'string' && entry.target.length <= 128 && /^frontend(?:\.[a-z][a-z0-9_]*)+$/.test(entry.target))) return false
  if (entry.fields !== undefined && !boundedObject(entry.fields, 4096)) return false
  if (entry.tags !== undefined && !(Array.isArray(entry.tags) && entry.tags.length <= 16 && entry.tags.every(v => typeof v === 'string' && v.length <= 64))) return false
  if (!Reflect.ownKeys(entry).every(key => fields.has(key)) || !validText(entry)) return false
  return required.every(key => Object.hasOwn(entry, key) && entry[key]?.trim()) && validNumbers(entry)
}

export function bindLogging(contents, page, logger) {
  attachDiagnostics(contents, logger)
  const allowed = rateLimit(512)
  contents.ipc.handle('ssmt4:logging:write', async (event, data) => {
    try {
      if (!authorizedFrame(contents, page, event)) return 'unauthorized'
      const origin = item => ({ ...item, processId: contents.getOSProcessId() })
      if (Array.isArray(data)) {
        if (!data.length || data.length > 64 || !allowed(data.length) || !data.every(validateEntry)) return 'invalid'
        return await logger.request('batch', { events: data.map(origin) })
      } else {
        if (!allowed() || !validateEntry(data)) return 'invalid'
        await logger.send(origin(data))
      }
      // 未启用的等级也是成功处理，由宿主策略决定实际写入。
      return 'ok'
    } catch {
      // Electron 会自行打印处理器异常。向 preload 返回安全的固定状态。
      return 'unavailable'
    }
  })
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
}

// 日志查看器的读取权限只由独立窗口接收，主文档拿到的仅是打开请求。
export function bindDesktopDiagnostics(contents, page, handlers) {
  bindWindowDiagnostics(contents, page, handlers)
  bindOpenLogViewer(contents, page, handlers.openViewer)
  bindLogStoragePolicy(contents, page, handlers.logger)
}
