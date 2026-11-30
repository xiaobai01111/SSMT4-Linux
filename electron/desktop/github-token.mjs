import { executeNative } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

async function githubToken(root, token, id) {
  const args = ['ui-preferences', 'github-token']
  const options = { timeout: 5000, maxBuffer: 4096 }
  // 无参数只读配置状态，只有显式 null 才清除。明文不能进入命令行。
  if (token === null) args.push('clear')
  else if (token !== undefined) {
    args.push('save')
    options.input = token
  }
  const { stdout } = await executeNative(helperPath(root), args, options, id)
  // 只接受两种布尔回执，格式异常时不把原始输出放进日志或转发给页面。
  const status = stdout.trim()
  if (status === 'true') return true
  if (status === 'false') return false
  throw new Error('GitHub 令牌助手回执无效')
}

export function bindGithubToken(contents, page, { root }) {
  // 同一窗口的读取必须排在清除或保存之后，避免界面显示旧的配置状态。
  let pending = Promise.resolve()
  contents.ipc.handle('ssmt4:github-token', (event, ...args) => {
    if (!authorizedFrame(contents, page, event) || args.length > 1) return null
    const [token] = args
    // 在启动助手前拒绝无效格式；令牌只经 stdin 交付，不参与事件字段。
    if (args.length && token !== null && !(typeof token === 'string' && token.length <= 256 && /^[A-Za-z0-9_-]+$/.test(token))) return null
    // 事件只区分动作，诊断不携带令牌或令牌长度。
    const action = token === undefined ? 'read' : token === null ? 'clear' : 'save'
    const trace = operation(contents, { module: 'github_token', event: action, code: 'ELECTRON_PREFERENCES' }, !args.length)
    pending = pending.then(async () => trace.success(await githubToken(root, token, trace.id), true))
      .catch(error => trace.failure(error, { native: error.native, message: '读写 GitHub 令牌失败。' }))
    return pending
  })
}
