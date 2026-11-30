import { attachDiagnostics } from './operation.mjs'
import { textLimits } from '../../src/shared/log-fields.ts'
import { boundedObject, rateLimit } from './diagnostic-input.mjs'

// 页面只能向宿主提交有界的原始值。会话、来源和时间由宿主生成。
const required = ['module', 'event', 'message']
const levels = new Set(['INFO', 'ERROR', 'DEBUG', 'WARN', 'FATAL', 'TRACE', 'WARNING', 'CRITICAL'])
const fields = new Set(['level', 'line', 'durationMs', 'tags', 'fields', ...Object.keys(textLimits)])

// 游戏库、Dock 与下载中心共用稳定 ID；名称、目录和 URL 都不是游戏标识。
export const validGameId = id => typeof id === 'string' && /^[a-z0-9_-]{1,96}$/.test(id)

export function isRendererLevel(value) {
  return levels.has(value)
}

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

export function sameDocument(address, page) {
  const actual = URL.parse(address)
  const expected = new URL(page)
  if (!actual) return false
  // Hash 路由在同一文档内切换。file URL 仍需核对完整文件路径。
  actual.hash = ''
  expected.hash = ''
  return actual.href === expected.href
}

export function authorizedFrame(contents, page, event) {
  // 导航期间的旧帧也可能提交请求，须匹配当前窗口、主帧和文档。
  const frame = event.senderFrame
  return event.sender === contents && frame && frame === contents.mainFrame && sameDocument(frame.url, page)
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
