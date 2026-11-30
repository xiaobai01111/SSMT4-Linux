import { executeNative as execute } from '../shared/helper-error.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { helperPath } from '../shared/helper.mjs'
import { operation } from '../shared/operation.mjs'

async function reportCheck({ sources, worktree }, trace, log) {
  if (worktree) {
    void log('INFO', 'check_finished', '已比较工作树程序版本')
    return
  }
  // 404 只是尚无发布；真实的来源读取故障不丢弃其他来源的数据。
  const failed = sources.filter(source => source.release?.error)
  if (!failed.length) {
    const unavailable = sources.filter(source => source.release?.status === 'unavailable').length
    void log(unavailable ? 'WARNING' : 'INFO', 'check_finished', `已检测 ${sources.length} 个发布来源，不可用 ${unavailable} 个`)
    return
  }
  // 同一轮检测的失败来源共享一个诊断号，便于从任一来源定位记录。
  const { operationId } = await trace.failure(new Error(failed.map(source => source.release.error).join(' · ')))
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
  return args.length === 0 && ['read', 'check', 'edit'].includes(action)
}

export function bindVersionCheck(contents, page, { root, openConfig, openRelease, log }) {
  let sources = []
  // 页面只传来源序号。可打开的外部地址来自最近一次原生版本检测回执。
  async function run(action, index, trace) {
    if (action === 'open') return openCachedRelease(sources[index]?.release, openRelease)
    // 开始新操作时撤销旧发布页，失败后必须再次检测。
    sources = []
    const { stdout } = await execute(helperPath(root), ['ui-version', action], { cwd: root, maxBuffer: 2 * 1024 * 1024 }, trace.id)
    const result = JSON.parse(stdout)
    if (action === 'edit') {
      // 助手只返回当前检测使用的程序来源文件。
      const failure = await openConfig(result)
      if (failure) throw new Error(failure)
      return { opened: true }
    }
    // 缺少来源数组是协议错误，不等价于没有配置发布来源。
    if (!Array.isArray(result?.sources)) throw new Error('程序版本回执缺少发布来源')
    // 工作树的比较结果不是发布页授权。
    if (!result.worktree) sources = result.sources
    if (action === 'check') await reportCheck(result, trace, log)
    return { report: result }
  }

  let pending = Promise.resolve()
  contents.ipc.handle('ssmt4:version-check', (event, action, ...args) => {
    if (!authorizedFrame(contents, page, event)) return null
    if (!allowedAction(action, args)) return null
    const trace = operation(contents, { module: 'version_check', event: action, code: 'VERSION_CHECK' }, action === 'read')
    // 同一窗口顺序处理检测与打开发布页，过期请求无法修改新一轮状态。
    pending = pending.then(async () => trace.success(await run(action, args[0], trace), true))
      .catch(error => trace.failure(error, {
        native: error.native, message: error.native ? error.message.slice(0, 2048) : '程序版本操作失败。',
        errorCode: error.native ? undefined : 'VERSION_OPERATION_FAILED',
      }))
    return pending
  })
}
