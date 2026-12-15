import { requestNative } from '../transport/native.mjs'
import { bindOperation } from './request.mjs'

async function openCachedRelease(url, openRelease) {
  // 只转交后端单独授权的地址，页面提交的参数始终是序号。
  if (typeof url !== 'string') return { error: 'VERSION_CHECK_REQUIRED', errorCode: 'VERSION_CHECK_REQUIRED' }
  await openRelease(url)
  return { opened: true }
}

function allowedAction(action, args) {
  if (action === 'open') return args.length === 1 && Number.isSafeInteger(args[0])
  return args.length === 0 && ['read', 'check', 'check-preview', 'edit'].includes(action)
}

function validFrame(reply) {
  if (!Array.isArray(reply?.report?.sources) || !Array.isArray(reply.pages)) return false
  // 拒绝下标错位的回执。地址能力不得被拼接到公开报告中。
  if (reply.pages.length && reply.pages.length !== reply.report.sources.length) return false
  return reply.pages.every(page => page === null || typeof page === 'string' && page.startsWith('https://'))
}

function transfer(reply, log) {
  // 业务助手可以同时交付可展示的报告和一次原生诊断，沿用公共 IPC 的写者和编号校验。
  if (reply.diagnostic) {
    throw Object.assign(new Error(reply.diagnostic.cause), { native: reply.diagnostic, report: reply.report })
  }
  if (reply.log) void log(...reply.log)
  return { report: reply.report }
}

export function bindVersionCheck(contents, page, { root, openConfig, openRelease, log }) {
  let pages = []
  async function run(action, index, id) {
    if (action === 'open') return openCachedRelease(pages[index], openRelease)
    // 开始新操作时撤销旧授权，失败时不恢复上次回执。
    pages = []
    const reply = await requestNative(root, ['ui-version', action], { maxBuffer: 2 * 1024 * 1024 }, id)
    if (action === 'edit') {
      // 仅使用助手交付的配置路径，渲染器不能自行指定。
      const failure = await openConfig(reply)
      if (failure) throw new Error(failure)
      return { opened: true }
    }
    if (!validFrame(reply)) throw new Error('程序版本回执无效')
    pages = reply.pages
    return transfer(reply, log)
  }

  // 同一窗口顺序处理检测与打开发布页，过期请求无法修改新一轮状态。
  bindOperation(contents, { page, channel: 'ssmt4:version-check', serial: true }, (_event, action, ...args) => {
    if (!allowedAction(action, args)) return null
    return {
      module: 'version_check', event: action, code: 'VERSION_CHECK', polling: action === 'read',
      quiet: action === 'check' || action === 'check-preview', skip: result => result.errorCode === 'VERSION_CHECK_REQUIRED',
      failure: error => ({
        message: error.native ? error.message.slice(0, 2048) : 'VERSION_OPERATION_FAILED',
        errorCode: error.native ? undefined : 'VERSION_OPERATION_FAILED',
      }),
      // 附带诊断的报告只向页面交付公开部分，不把来源错误提升为整轮失败。
      onFailure: (detail, error) => error?.report ? { report: error.report } : detail,
      run: id => run(action, args[0], id),
    }
  })
}
