import { randomUUID } from 'node:crypto'
import { constants } from 'node:fs'
import { open } from 'node:fs/promises'
import { isAbsolute } from 'node:path'
import { authorizedFrame } from '../shared/ipc.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { helperPath } from '../shared/helper.mjs'
import { executeNative, parseNativeReply } from '../shared/helper-error.mjs'

const maxReportBytes = 64 * 1024
const decoder = new TextDecoder('utf-8', { fatal: true })
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/
const failed = { error: '诊断摘要操作失败。', errorCode: 'METADATA_DIAGNOSTIC_REPORT_FAILED' }
const expired = { ...failed, errorCode: 'METADATA_DIAGNOSTIC_REPORT_EXPIRED' }

async function nativeReply(root, { action, key }, input) {
  // 摘要和目录仅走管道。原生 stderr、解析异常和文件系统错误都不进入桌面日志。
  const { stdout } = await executeNative(helperPath(root), ['ui-metadata', action], {
    cwd: root, encoding: 'buffer', maxBuffer: 2 * maxReportBytes + 32, input,
  })
  const reply = parseNativeReply(decoder.decode(stdout))
  if (!reply || Object.keys(reply).length !== 1 || !Object.hasOwn(reply, key)) throw new Error('诊断摘要回执无效')
  return reply[key]
}

async function readReport(root) {
  const text = await nativeReply(root, { action: 'diagnostic-report', key: 'text' })
  if (typeof text !== 'string' || !text.endsWith('\n') || !text.isWellFormed() || Buffer.byteLength(text) > maxReportBytes) {
    throw new Error('诊断摘要正文无效')
  }
  // 原生端负责脱敏 schema；这里只检查回执边界，不重新序列化用户看到的字节。
  const body = parseNativeReply(text)
  const receipt = body?.receipt?.status
  if (body?.schemaVersion !== 1 || !['saved', 'missingStore', 'noReceipt', 'unavailable'].includes(receipt)) throw new Error('诊断摘要状态无效')
  return { id: randomUUID(), text, receipt }
}

export function bindDiagnosticReport(window, page, { root, dialog }) {
  const contents = window.webContents
  let preview, busy = false, generation = 0, navigating = false
  function invalidate() {
    generation++
    preview = undefined
  }
  contents.on('did-start-navigation', (event, _url, samePage, mainFrame) => {
    // 主文档一开始更换就撤销授权；hash 路由和子帧不影响当前预览。
    if (!(event.isMainFrame ?? mainFrame) || (event.isSameDocument ?? event.isInPlace ?? samePage)) return
    navigating = true
    invalidate()
  })
  contents.on('did-navigate', () => { navigating = false })
  // 如果完整导航中止，原页面可以重新预览，但不能恢复已经作废的确认。
  contents.on('did-stop-loading', () => { navigating = false })
  contents.on('render-process-gone', invalidate)
  contents.once('destroyed', invalidate)

  // 页面只持一个预览授权；保存请求不能提交自己的诊断正文或输出文件名。
  async function save(id, current) {
    if (preview?.id !== id) return expired
    const { canceled, filePaths } = await dialog.showOpenDialog(window, { properties: ['openDirectory'] })
    if (!current()) return null
    if (canceled) return { value: { status: 'cancelled' } }
    if (filePaths.length !== 1 || !isAbsolute(filePaths[0])) return failed
    const directory = filePaths[0]
    const handle = await open(directory, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW)
    try {
      // 目录句柄保留到原生回执，避免目录替换后设备号和 inode 被提前复用。
      const { dev, ino } = await handle.stat({ bigint: true })
      if (!current()) return null
      const input = JSON.stringify({ directory, device: String(dev), inode: String(ino), id, text: preview.text })
      // 原生发布回执可能丢失；一旦提交，旧授权不能用于另一目录再次发布。
      preview = undefined
      const status = await nativeReply(root, { action: 'export-report', key: 'status' }, input)
      if (status !== 'saved' && status !== 'publishedUnsynced') return expired
      return { value: { status, filename: `ssmt4-diagnostic-${id}.json` } }
    } finally {
      // 关闭只读描述符失败不能改变已经确认的发布结果。
      await handle.close().catch(() => {})
    }
  }

  bindOperation(contents, { page, channel: 'ssmt4:metadata:diagnostic-report' }, (event, action, ...args) => {
    const document = generation
    const current = () => !navigating && document === generation && !contents.isDestroyed() && authorizedFrame(contents, page, event)
    if (!current()) return null
    const isPreview = action === 'preview' && args.length === 0
    const isSave = action === 'save' && args.length === 1 && typeof args[0] === 'string' && uuid.test(args[0])
    if (!isPreview && !isSave) return null
    // 不排队，否则前一次取消后，累积的点击仍可能打开额外的选择器。
    if (busy) return failed
    return {
      // 诊断摘要是用户手动生成的，不为预览或取消写入操作结果。
      module: 'metadata', event: isSave ? 'export-report' : 'diagnostic-report', code: 'ELECTRON_METADATA_DIAGNOSTIC_REPORT',
      quiet: true,
      skip: result => result === null || result?.value?.status === 'cancelled',
      onFailure: reply => current() ? reply : null,
      run: async () => {
        busy = true
        try {
          if (isSave) {
            const result = await save(args[0], current)
            return current() ? result : null
          }
          preview = undefined
          const report = await readReport(root)
          if (!current()) return null
          preview = report
          return { value: report }
        } catch {
          // 返回公开状态而不是包含所选目录或报告正文的异常。
          if (!current()) return null
          return isSave && !preview ? expired : failed
        } finally {
          busy = false
        }
      },
    }
  })
}
