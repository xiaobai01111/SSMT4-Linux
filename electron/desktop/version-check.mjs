import { executeNative as execute, parseNativeReply } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { bindOperation, observeOperation } from '../shared/business-ipc.mjs'

async function reportCheck(contents, { sources, worktree, includePrereleases }, log) {
  if (worktree && !includePrereleases) {
    void log('INFO', 'check_finished', '已比较工作树程序版本')
    return
  }
  // 已确认暂无正式版不是访问故障；只有来源返回错误时才分配诊断号。
  const failed = sources.filter(source => source.release?.error)
  if (!failed.length) {
    void log('INFO', 'check_finished', `已检测 ${sources.length} 个发布来源`)
    return
  }
  // 同一轮检测的失败来源共享一个诊断号，便于从任一来源定位记录。
  const { operationId } = await observeOperation(contents, {
    module: 'version_check', event: 'check_sources', code: 'VERSION_CHECK',
    run: () => ({ error: failed.map(source => source.release.error).join(' · ') }),
  })
  if (!operationId) return
  for (const source of failed) source.release.error += ' [诊断 ' + operationId + ']'
}

async function openCachedRelease(release, openRelease) {
  if (release?.status !== 'update') return { error: '请重新检测程序版本。', errorCode: 'VERSION_CHECK_REQUIRED' }
  await openRelease(release.page)
  return { opened: true }
}

function allowedAction(action, args) {
  if (action === 'open') return args.length === 1 && Number.isSafeInteger(args[0])
  return args.length === 0 && ['read', 'check', 'check-preview', 'edit'].includes(action)
}

export function bindVersionCheck(contents, page, { root, openConfig, openRelease, log }) {
  let sources = []
  // 页面只传来源序号。可打开的外部地址来自最近一次原生版本检测回执。
  async function run(action, index, id) {
    if (action === 'open') return openCachedRelease(sources[index]?.release, openRelease)
    // 开始新操作时撤销旧发布页，失败后必须再次检测。
    sources = []
    const { stdout } = await execute(helperPath(root), ['ui-version', action], { cwd: root, maxBuffer: 2 * 1024 * 1024 }, id)
    const result = parseNativeReply(stdout)
    if (action === 'edit') {
      // 助手只返回当前模式实际使用的版本配置路径。
      const failure = await openConfig(result)
      if (failure) throw new Error(failure)
      return { opened: true }
    }
    // 缺少来源数组是协议错误，不等价于没有配置发布来源。
    if (!Array.isArray(result?.sources)) throw new Error('程序版本回执缺少发布来源')
    // 只有在线检测能授权发布页。本地工作树比较和读取配置都不是授权。
    if ((action === 'check' && !result.worktree) || (action === 'check-preview' && result.includePrereleases === true)) sources = result.sources
    if (action === 'check' || action === 'check-preview') await reportCheck(contents, result, log)
    return { report: result }
  }

  // 同一窗口顺序处理检测与打开发布页，过期请求无法修改新一轮状态。
  bindOperation(contents, { page, channel: 'ssmt4:version-check', serial: true }, (_event, action, ...args) => {
    if (!allowedAction(action, args)) return null
    return {
      module: 'version_check', event: action, code: 'VERSION_CHECK', polling: action === 'read',
      // 检测结果会记录来源数或工作树比较，不再重复写一条通用完成记录。
      quiet: action === 'check' || action === 'check-preview', skip: result => result.errorCode === 'VERSION_CHECK_REQUIRED',
      failure: error => ({
        message: error.native ? error.message.slice(0, 2048) : '程序版本操作失败。',
        errorCode: error.native ? undefined : 'VERSION_OPERATION_FAILED',
      }),
      run: id => run(action, args[0], id),
    }
  })
}
