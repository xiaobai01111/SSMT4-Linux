import { downloadSocket, invalidReply } from '../../transport/downloads.mjs'
import { bindOperation } from '../request.mjs'
import { cache } from './cache-management.mjs'
import { downloads, verification } from './game-directory.mjs'

// preload 按位置传参，套接字按名称传参。只从当前窗口通道自己的动作表中取键序。
// 可选参数只能出现在末位，显式提供时仍须通过该字段的线上类型检查。
function decodeAction(actions, [op, ...args]) {
  if (typeof op !== 'string' || !Object.hasOwn(actions, op)) return null
  const { fields, optional, reply, polling = false } = actions[op]
  const entries = Object.entries(fields)
  if (optional && args.length > entries.length) entries.push(...Object.entries(optional))
  if (entries.length !== args.length) return null
  const request = { op }
  for (const [index, [key, accepts]] of entries.entries()) {
    if (!accepts(args[index], request)) return null
    request[key] = args[index]
  }
  return { request, reply, polling }
}

// 空回执必须明确登记。其他动作只接收与本次请求匹配的 JSON 对象。
function validValue(accepts, value, request) {
  if (accepts === null) return value === null
  return value && Object.getPrototypeOf(value) === Object.prototype && accepts(value, request)
}

function readError(reply, operationId) {
  if (typeof reply.error !== 'string' || !reply.error.trim() || Object.hasOwn(reply, 'value')) {
    throw invalidReply()
  }
  const failure = { error: reply.error }
  if (typeof reply.errorCode === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(reply.errorCode)) {
    failure.errorCode = reply.errorCode
    if (reply.errorParams && typeof reply.errorParams === 'object' && !Array.isArray(reply.errorParams)) failure.errorParams = reply.errorParams
  }
  // 只信任当前请求的原生审计标记，不允许旧编号抑制本次故障。
  if (operationId && reply.operationId === operationId) failure.operationId = operationId
  return failure
}

function unpack(reply, envelope, accepts) {
  if (!reply || typeof reply !== 'object' || Array.isArray(reply)) throw invalidReply()
  // 反序列化失败的帧没有业务操作，沿用 IPC 拒绝时的空响应。
  if (reply.rejected === true && Object.keys(reply).length === 1) return { result: null, skip: true }
  if (Object.hasOwn(reply, 'error')) {
    const result = readError(reply, envelope.operationId)
    return { result, skip: reply.expected === true && (!envelope.operationId || reply.errorCode === 'DOWNLOAD_SHUTDOWN') }
  }
  const { value } = reply
  if (!validValue(accepts, value, envelope.request)) throw invalidReply()
  // 附带错误的成功帧仍需通过公共诊断通道取得关联编号。
  if (reply.embedded === true) return { result: { value, ...readError(value) } }
  return { result: { value } }
}

function requestOperation(window, { request, reply, polling }, dispatch) {
  let skip = false
  return {
    module: 'download_center', event: request.op, code: 'DOWNLOAD_IPC', taskId: request.jobId, gameId: request.gameId,
    polling, quiet: true, failure: error => ({ message: error.message }),
    skip: () => skip,
    // 保留宿主指定的诊断层级，错误可以附着于一份仍可展示的回执。
    onFailure({ value, ...failure }) {
      return value ? { value: { ...value, ...failure } } : failure
    },
    async run(id) {
      // 轮询与翻页只在失败或恢复时记账，扫描和保存仍附带独立的诊断号。
      const envelope = { window, request, operationId: polling ? undefined : id }
      const response = unpack(await dispatch(envelope), envelope, reply)
      skip = response.skip
      return response.result
    },
  }
}

export function downloadCenter(available) {
  const { dispatch, shutdown } = downloadSocket(available)
  return {
    shutdown,
    bind(contents, page) {
      // 仅主进程可以选择窗口协议名，渲染器只提供该通道声明的参数。
      const bind = (window, actions) => bindOperation(contents, { page, channel: 'ssmt4:' + window }, (_event, ...args) => {
        const request = decodeAction(actions, args)
        return request ? requestOperation(window, request, dispatch) : null
      })
      bind('downloads', downloads)
      bind('cache', cache)
      bind('game-verification', verification)
    },
  }
}
