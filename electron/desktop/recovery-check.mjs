import { execFile } from 'node:child_process'
import { helperEnv, helperFailure, parseNativeReply } from '../shared/helper-error.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'

const cancelled = { error: '检查已取消', errorCode: 'METADATA_CHECK_CANCELLED' }

// 取消绕开恢复写者的串行队列，但只对这个文档刚创建的检查有效。
export function bindCheckControl(contents, page) {
  let active
  const cancel = () => {
    if (!active || active.publishing) return false
    active.stopped = true
    return true
  }
  bindOperation(contents, { page, channel: 'ssmt4:metadata:cancel-check' }, (_event, ...args) => {
    if (args.length !== 1 || !active || args[0] !== active.token) return { value: { requested: false } }
    return { value: { requested: cancel() } }
  })
  // 离开的文档不能撤销已进入提交阶段的检查，也不能把取消权交给下一页。
  contents.on('destroyed', cancel)
  contents.on('did-start-navigation', (event, _url, samePage, mainFrame) => {
    if ((event.isMainFrame ?? mainFrame) && !(event.isSameDocument ?? event.isInPlace ?? samePage)) cancel()
  })
  return token => {
    if (active) return null
    // 排队中的人工检查也占用此槽，直到它自己的最终回执结束。
    const job = { token, stopped: false, publishing: false,
      finish() { if (active === job) active = undefined } }
    active = job
    return job
  }
}

export function checkReport(file, { query, options, id }, job) {
  if (job.stopped) return Promise.resolve(cancelled)
  return new Promise((resolve, reject) => {
    const child = execFile(file, ['ui-metadata', 'check-interactive', ...query.slice(1)], {
      cwd: options.cwd, encoding: 'utf8', maxBuffer: options.maxBuffer, env: helperEnv(id),
    }, (error, stdout, stderr) => {
      if (error) return reject(helperFailure(stderr, id, error.signal ?? error.code))
      // 控制标记与最终 JSON 共用 stdout，不能作为回执字段送回页面。
      try {
        const value = parseNativeReply(stdout.replace(/^[.?]+/, ''))
        if (value?.cancelled === true) {
          if (!job.stopped || job.publishing) throw new Error('检查停止回执无效')
          return resolve(cancelled)
        }
        resolve({ value })
      } catch (cause) { reject(cause) }
    })
    // 原生端每发一个标记就等候回答，不在临界段杀进程、释放锁或猜测提交结果。
    // 子进程提早退出时可能拒收输入；最终退出状态和 stderr 仍由 execFile 回调处理。
    child.stdin.on('error', () => {})
    child.stdout.on('data', chunk => {
      if (chunk !== '.' && chunk !== '?') return
      if (job.stopped) return child.stdin.end()
      if (chunk === '.') return child.stdin.write('1')
      job.publishing = true
      child.stdin.end('1')
    })
  })
}
