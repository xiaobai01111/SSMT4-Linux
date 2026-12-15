import { execFile } from 'node:child_process'
import { helperPath } from './helper.mjs'
import { helperEnv, helperFailure, parseNativeReply } from './native.mjs'

const cancelled = { error: 'METADATA_CHECK_CANCELLED', errorCode: 'METADATA_CHECK_CANCELLED' }

export function checkReport(root, { query, maxBuffer, id }, job) {
  if (job.stopped) return Promise.resolve(cancelled)
  return new Promise((resolve, reject) => {
    // 与普通请求共享可信助手定位，仅双向进度握手需要单独持有子进程。
    const child = execFile(helperPath(root), ['ui-metadata', 'check-interactive', ...query.slice(1)], {
      cwd: root, encoding: 'utf8', maxBuffer, env: helperEnv(id),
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
