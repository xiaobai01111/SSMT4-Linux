import { isAbsolute } from 'node:path'
import { requestNative } from '../../transport/native.mjs'
import { bindOperation } from '../request.mjs'
import { documentPermit, exact, fields, identifier, ticketId } from './metadata-protocol.mjs'

const limit = 64 * 1024
const cancelled = { value: { status: 'cancelled' } }
const failed = { value: { status: 'failed' } }
const stale = { value: { status: 'stale' } }
const reportFailed = { error: 'METADATA_DIAGNOSTIC_REPORT_FAILED', errorCode: 'METADATA_DIAGNOSTIC_REPORT_FAILED' }
const expired = { ...reportFailed, errorCode: 'METADATA_DIAGNOSTIC_REPORT_EXPIRED' }

// 救援窗口只能使用宿主交付的绝对路径，禁止回退到开发助手或 PATH。
// 诊断预览的正文嵌入外层 JSON 后可能变长，单独给转义和固定字段留预算。
function transfer(root, action, body, readOnly = false) {
  const maxBuffer = action === 'diagnostic-preview' ? 2 * limit + 512 : limit
  const input = body && JSON.stringify(body)
  return requestNative(root, ['ui-metadata', action], { hostOnly: readOnly, input, encoding: 'buffer', maxBuffer })
}

// 每个文档的每个通道各持一个私有票据。点击不排队，避免用户取消后又弹出选择器。
function bindTransfer(contents, page, spec) {
  let busy = false
  const permit = documentPermit(contents, page, spec.revoke)
  const channel = 'ssmt4:metadata:' + spec.name
  bindOperation(contents, { page, channel }, (event, action, ...args) => {
    const current = permit(event)
    // 帧身份与命令形状均通过后才能查询忙碌状态。
    if (!current() || !spec.valid(action, args)) return null
    if (busy) return spec.failed
    return {
      module: 'metadata', event: spec.event(action), code: spec.code, quiet: true, skip: spec.skip,
      onFailure: reply => current() ? reply : null,
      run: async () => {
        busy = true
        try {
          const result = await spec.dispatch(action, args, current)
          return current() ? result : null
        } catch {
          // 选择器、恢复码和原生异常可能含私有正文，不能借诊断日志旁路出窗。
          return current() ? spec.failure(action) : null
        } finally {
          busy = false
        }
      },
    }
  })
}

// 页面没有传路径的入口。只接受本机选择器返回的单个绝对路径。
async function pick(selection, current) {
  const { canceled, filePaths } = await selection
  if (!current() || canceled) return null
  if (filePaths.length !== 1 || !isAbsolute(filePaths[0])) throw new Error('选择器回执无效')
  return filePaths[0]
}

function publication(value) {
  // 回执只显示单个文件名，不能泄漏所选目录或透传其它私有字段。
  const { status, filename } = value
  const valid = typeof filename === 'string' && filename && !filename.includes('/')
  if (!valid || !['saved', 'publishedUnsynced'].includes(status)) throw new Error('文件发布回执无效')
  return { status, filename }
}

function previewFrame(reply) {
  // 摘要正文后续逐字节交还助手，损坏的代理项不能在编码时被静默替换。
  if (!exact(reply, ['id', 'text', 'receipt']) || !ticketId(reply.id)) return false
  const { text, receipt } = reply
  if (typeof text !== 'string' || !text.isWellFormed() || Buffer.byteLength(text) > limit) return false
  return ['saved', 'missingStore', 'noReceipt', 'unavailable'].includes(receipt)
}

export function bindDiagnosticReport(contents, page, { root, chooseDirectory }) {
  let preview
  const revoke = () => { preview = undefined }
  bindTransfer(contents, page, {
    name: 'diagnostic-report', code: 'ELECTRON_METADATA_DIAGNOSTIC_REPORT', revoke, dispatch,
    event: action => action === 'save' ? 'export-report' : 'diagnostic-report',
    skip: result => result === null || result?.value?.status === 'cancelled',
    valid: (action, args) => action === 'preview' ? !args.length : action === 'save' && args.length === 1 && ticketId(args[0]),
    failed: reportFailed, failure: action => action === 'save' && !preview ? expired : reportFailed,
  })

  async function issuePreview(current) {
    // 发起新预览即撤销旧票据，即使助手没有返回新摘要。
    revoke()
    const report = await transfer(root, 'diagnostic-preview')
    if (!current() || !previewFrame(report)) return reportFailed
    preview = { id: report.id, text: report.text }
    return { value: report }
  }

  async function dispatch(action, [id], current) {
    if (action === 'preview') return issuePreview(current)
    if (preview?.id !== id) return expired
    const directory = await pick(chooseDirectory(), current)
    if (!directory || !current()) return cancelled
    // 冻结的正文只能提交一次。仅当 Rust 明确尚未发布，才允许原文档重选目录。
    const prior = preview
    revoke()
    const reply = await transfer(root, 'diagnostic-save', { directory, ...prior })
    if (exact(reply, ['retry']) && reply.retry === true) {
      if (current()) preview = prior
      return reportFailed
    }
    return exact(reply, ['status', 'filename']) ? { value: publication(reply) } : expired
  }
}

function portableRequest(action, args, readOnly) {
  // 只读窗口从分派处拒绝导出和排队，核验也固定使用无写入权限的原生命令。
  if (action === 'choose' || (!readOnly && action === 'export')) return !args.length
  if (!ticketId(args[0])) return false
  if (action === 'verify') return args.length === 2 && identifier(args[1])
  return args.length === 1 && (action === 'discard' || (!readOnly && action === 'apply'))
}

function publicPreview(value) {
  const view = fields(value, 'status id sourceId homeGameSelected homeGameIds currentHomeGameSelected canApply', ['homeGameIds'])
  // null 表示当前清单不可核验，不能转换为用户有意留空的清单。
  if (value.currentHomeGameIds === null) view.currentHomeGameIds = null
  else Object.assign(view, fields(value, 'currentHomeGameIds', ['currentHomeGameIds']))
  return view
}

export function bindPortableSettings(contents, page, { root, chooseSettings, readOnly = false }) {
  let candidate
  const revoke = () => { candidate = undefined }
  const native = (action, input) => transfer(root, 'portable-' + action, input, readOnly)
  bindTransfer(contents, page, {
    name: 'portable-settings', code: 'ELECTRON_METADATA_PORTABLE_SETTINGS', revoke, dispatch,
    event: action => 'portable-' + action, skip: () => true,
    valid: (action, args) => portableRequest(action, args, readOnly),
    failed, failure: action => action === 'apply' ? stale : failed,
  })

  async function choose(exporting, current) {
    revoke()
    const path = await pick(chooseSettings(exporting), current)
    if (!path || !current()) return cancelled
    const { ticket, value } = await native(exporting ? 'save' : 'select', { path })
    if (!current()) return null
    if (exporting) {
      if (!identifier(value.recoveryCode)) return failed
      return { value: { ...publication(value), recoveryCode: value.recoveryCode } }
    }
    // 只交付随机编号。正文留在本次选择的窗口中，页面不能替换它。
    if (!ticketId(value?.id) || typeof ticket !== 'string') return failed
    candidate = { id: value.id, ticket }
    return { value: fields(value, 'status id') }
  }

  async function verify(recoveryCode, current) {
    // 重新核验前撤销旧确认；失败时原文档仍可重试同一候选。
    delete candidate.confirmation
    const { id, ticket } = candidate
    const { value, confirmation } = await native(readOnly ? 'readonly' : 'verify', { id, ticket, recoveryCode })
    if (!current() || value?.id !== id) return failed
    const view = publicPreview(value)
    // 独立救援窗口永远不保留写入确认，包括旧助手意外返回的确认。
    if (!readOnly && confirmation) candidate.confirmation = confirmation
    else revoke()
    return { value: view }
  }

  async function dispatch(action, [id, recoveryCode], current) {
    if (action === 'choose' || action === 'export') return choose(action === 'export', current)
    if (action === 'discard') {
      if (candidate?.id === id) revoke()
      return null
    }
    if (candidate?.id !== id) return stale
    if (action === 'verify') return verify(recoveryCode, current)
    // 排队前消费一次性授权；丢失回执也不得重放。
    const input = candidate.confirmation
    if (!input) return stale
    revoke()
    const { value } = await native('queue', input)
    return { value: fields(value, 'status') }
  }
}
