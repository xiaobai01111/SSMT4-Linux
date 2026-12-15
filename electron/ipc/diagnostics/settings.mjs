import { logStorageFormPacket, logStoragePacket } from '../../../src/shared/diagnostics/logStorage.ts'
import { failureCodes } from '../../transport/log/log-wire.mjs'
import { authorizedFrame, rateLimit } from '../frame.mjs'
import { operation } from '../../transport/log/operation.mjs'

export function bindOpenLogViewer(contents, page, openViewer) {
  const allowed = rateLimit(20)
  let pending = 0
  // 打开查看器并不会把日志正文、游标或路径交给主页面。
  contents.ipc.handle('ssmt4:diagnostics:open-viewer', async (event, ...args) => {
    if (args.length || !authorizedFrame(contents, page, event) || pending >= 4 || !allowed()) return { ok: false }
    // 打开操作可能等待页面加载；单独限制在途请求，不消耗日志读取配额。
    pending++
    const trace = operation(contents, { module: 'diagnostics', event: 'open_viewer', code: 'LOG_VIEWER_OPEN' })
    try {
      if (await openViewer() === false) return { ok: false }
      return { ok: true }
    } catch (cause) {
      // 页面只收到错误标识及诊断号，不接触窗口加载错误或本机文件路径。
      if (!authorizedFrame(contents, page, event)) return { ok: false }
      return trace.failure(cause, { message: 'LOG_VIEWER_OPEN' })
    } finally {
      pending--
    }
  })
}

// 两种读取格式均无写者参数。只有设置页需要当前宿主的表单约束。
function readFrame(input) {
  if (!input.length) return { action: 'storagePolicy', args: {}, accepts: logStoragePacket }
  if (input.length === 1 && input[0] === 'form') return { action: 'storagePolicyForm', args: {}, accepts: logStorageFormPacket }
}

function saveFrame(input) {
  if (input.length === 1 && logStoragePacket(input[0])) {
    return { action: 'setStoragePolicy', args: input[0], accepts: logStoragePacket }
  }
}

export function bindLogStoragePolicy(contents, page, writer) {
  const allowed = rateLimit(4)
  let pending = false
  const isAuthorized = event => !contents.isDestroyed() && authorizedFrame(contents, page, event)

  function handle(channel, decode) {
    contents.ipc.handle(channel, async (event, ...input) => {
      if (pending || !isAuthorized(event) || !allowed()) return { ok: false }
      const frame = decode(input)
      if (!frame) return { ok: false }
      const { action, args, accepts } = frame
      // 读取和保存共享单个在途名额，不能占满写者处理日志的队列。
      pending = true
      const reading = action !== 'setStoragePolicy'
      const trace = operation(contents, { module: 'diagnostics', event: action, code: 'LOG_STORAGE_POLICY' }, reading)
      try {
        const value = await writer.request(action, args)
        // 等待回执期间可能已关闭或导航，不把结果交给失去权限的页面。
        if (!isAuthorized(event)) return { ok: false }
        if (!accepts(value)) throw new Error('LOG_STORAGE_INVALID_REPLY')
        return trace.success({ ok: true, value }, true)
      } catch (cause) {
        if (!isAuthorized(event)) return { ok: false }
        // 暴露明确登记的写者状态，不回显底层原因。已发布与未提交的提示由界面区分。
        const errorCode = failureCodes.has(cause?.code) ? cause.code : undefined
        return trace.failure(cause, { errorCode, message: 'LOG_STORAGE_POLICY' })
      } finally {
        pending = false
      }
    })
  }

  // 每个入口都绑定固定的写者动作，页面既不选择动作也不指定配置路径。
  handle('ssmt4:diagnostics:storage-policy', readFrame)
  handle('ssmt4:diagnostics:set-storage-policy', saveFrame)
}
