import { authorizedFrame } from './frame.mjs'
import { requestNative } from '../transport/native.mjs'
import { operation } from '../transport/log/operation.mjs'

function thrownFailure(trace, error, failure) {
  const notice = typeof failure === 'function' ? failure(error) : { message: failure ?? 'IPC_REQUEST_FAILED' }
  // 助手帧尚未进入写者；只转交本次请求的原生现场。仅有退出状态的错误仍由桌面记录。
  const native = error.native?.operationId === trace.id ? error.native : undefined
  return trace.failure(error, { native, errorCode: error.errorCode, errorParams: error.errorParams, ...notice })
}

async function returnedFailure(trace, result) {
  const { error, errorCode, errorParams, operationId } = result
  // 带本次编号的业务回执表示原生已记录。未编号的失败即使没有抛错，也在这里采集。
  const recorded = Boolean(trace.id && trace.id === operationId)
  const detail = await trace.failure({ message: error }, { recorded, errorCode, errorParams })
  const reply = { ...result, ...detail }
  if (!detail.operationId) delete reply.operationId
  return reply
}

const canceled = result => result === null || result === false || result?.status === 'canceled'

function reasonFor(reason) {
  if (reason instanceof Error) return reason
  // Promise 可以用任意值拒绝；不执行未知对象上的 JSON 或字符串转换。
  return { message: typeof reason === 'string' ? reason : '操作抛出了非 Error 对象' }
}

export async function observeOperation(contents, spec) {
  // 日志上下文只选取允许的标识；不复制 IPC 载荷、用户设置或业务回执。
  const { module, event, code, gameId, taskId } = spec
  const trace = operation(contents, { module, event, code, gameId, taskId }, spec.polling)
  let result
  try {
    result = await spec.run(trace.id)
  } catch (reason) {
    const error = reasonFor(reason)
    const reply = await thrownFailure(trace, error, spec.failure)
    return spec.onFailure ? spec.onFailure(reply, error) : reply
  }
  // 取消和预期的前置状态既不是失败，也不能清除之前的轮询故障。
  if ((spec.skip ?? canceled)(result)) return result
  if (typeof result?.error !== 'string') return trace.success(result, spec.quiet)
  const reply = await returnedFailure(trace, result)
  return spec.onFailure ? spec.onFailure(reply) : reply
}

export function bindOperation(contents, { page, channel, denied = null, serial = false }, prepare) {
  let queue = serial && Promise.resolve()
  contents.ipc.handle(channel, (event, ...args) => {
    if (!authorizedFrame(contents, page, event)) return denied
    // prepare 只解码和校验；未经批准的调用拿不到操作号，也不会排入写入队列。
    const spec = prepare(event, ...args)
    if (typeof spec?.run !== 'function') return spec
    if (!serial) return observeOperation(contents, spec)
    // 每个通道只执行一次业务动作；上一项异常不能使后续合法请求失去执行机会。
    const execute = () => observeOperation(contents, spec)
    return queue = queue.then(execute, execute)
  })
}

// 普通请求共用帧授权、排队、诊断和原生传输。固定命令不接受页面参数，动态参数由通道逐项投影。
export function bindNative(contents, page, port) {
  const { root, channel, serial, command, options, reply, share, ...trace } = port
  const fixed = Array.isArray(command)
  let pending
  bindOperation(contents, { page, channel, serial }, (_event, ...args) => {
    if (fixed && args.length) return null
    const frame = fixed ? { args: command } : command(args)
    if (!frame) return null
    const sendFrame = id => requestNative(root, frame.args, { ...options, input: frame.input }, id).then(reply)
    return {
      ...trace, ...frame.trace,
      // 只有同一窗口、同一固定查询可以合并并发读取。写入总是逐次交付。
      run(id) {
        if (!fixed || !share) return sendFrame(id)
        return pending ??= sendFrame(id).finally(() => { pending = undefined })
      },
    }
  })
}
