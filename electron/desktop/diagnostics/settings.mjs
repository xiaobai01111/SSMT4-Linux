import { validLogStoragePolicy } from '../../../src/shared/diagnostics/log-storage.ts'
import { volumeReason } from '../../../src/shared/metadata-status.ts'
import { authorizedFrame } from '../../shared/ipc.mjs'
import { rateLimit } from '../../shared/diagnostic-input.mjs'
import { operation } from '../../shared/operation.mjs'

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
      // 页面只收到安全提示及诊断号，不接触窗口加载错误或本机文件路径。
      if (!authorizedFrame(contents, page, event)) return { ok: false }
      return trace.failure(cause, { message: '无法打开日志窗口。' })
    } finally {
      pending--
    }
  })
}

export function bindLogStoragePolicy(contents, page, writer) {
  const allowed = rateLimit(4)
  let pending = false
  const isAuthorized = event => !contents.isDestroyed() && authorizedFrame(contents, page, event)

  function handle(channel, action, requestArgs) {
    contents.ipc.handle(channel, async (event, ...input) => {
      if (pending || !isAuthorized(event) || !allowed()) return { ok: false }
      const args = requestArgs(input)
      if (!args) return { ok: false }
      // 读取和保存共享单个在途名额，不能占满写者处理日志的队列。
      pending = true
      const reading = action === 'storagePolicy'
      const trace = operation(contents, { module: 'diagnostics', event: action, code: 'LOG_STORAGE_POLICY' }, reading)
      try {
        const value = await writer.request(action, args)
        // 等待回执期间可能已关闭或导航，不把结果交给失去权限的页面。
        if (!isAuthorized(event)) return { ok: false }
        if (!validLogStoragePolicy(value)) throw new Error('日志写入器返回了无效的存储策略。')
        return trace.success({ ok: true, value }, true)
      } catch (cause) {
        if (!isAuthorized(event)) return { ok: false }
        const published = !reading && cause?.code === 'CONFIG_PUBLISHED_UNSYNCED'
        const readOnly = !reading && cause?.code === 'CONFIG_READ_ONLY'
        const errorCode = published || readOnly || volumeReason(cause?.code) ? cause.code : undefined
        const message = published ? '日志存储设置已写入，但未能同步配置目录。'
          : readOnly ? '配置目录以只读方式挂载，未保存日志存储设置。'
          : reading ? '无法读取日志存储设置。' : '无法保存日志存储设置。'
        return trace.failure(cause, { errorCode, message })
      } finally {
        pending = false
      }
    })
  }

  // 每个入口都绑定固定的写者动作，页面既不选择动作也不指定配置路径。
  handle('ssmt4:diagnostics:storage-policy', 'storagePolicy', input => input.length === 0 ? {} : null)
  handle('ssmt4:diagnostics:set-storage-policy', 'setStoragePolicy',
    input => input.length === 1 && validLogStoragePolicy(input[0]) ? input[0] : null)
}
