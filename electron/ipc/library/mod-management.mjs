import { requestNative } from '../../transport/native.mjs'
import { windowPaths } from './paths.mjs'
import { boundedObject, positiveId, validGameId } from '../frame.mjs'
import { bindOperation } from '../request.mjs'
import { acceptsRemote, remoteReply } from './remote-mods.mjs'

const failure = 'MOD_MANAGEMENT_UNAVAILABLE'
const unavailable = { error: failure }
const oversized = { error: 'MOD_MANAGEMENT_PACKET_TOO_LARGE' }
// 只排除主进程自己的验证拒绝，助手返回的同形错误仍要自动采集。
const skipReply = reply => reply == null || reply === unavailable || reply === oversized
const limit = 64 * 1024
// 按正文类型确定通道允许的动作，未知动作不能复用部署消息的形状。
const queries = new Set(['read', 'local', 'releases'])
const deployments = new Set(['deploy', 'undeploy', 'undeploy-retired'])
const targets = new Set(['mods', 'remote-mods', 'mod-folder', 'inspect-mod-assets', 'open-mod-assets'])
const pickers = new Set(['import', 'import-archive'])

function acceptsOperation(op) {
  if (!op || typeof op.kind !== 'string' || Array.isArray(op)) return false
  // 枚举标签只准使用字符串，防止对象标签在原生解码时变成另一种动作。
  if (['action', 'provider'].some(key => Object.hasOwn(op, key) && typeof op[key] !== 'string')) return false
  // 正文不能包含文件路径、下载直链或附件。受控的原生选择器稍后才有权补入一个路径。
  if (['path', 'url', 'file'].some(key => Object.hasOwn(op, key))) return false
  // 选择器只接受动作。来源、会话和路径均由主进程交接，旧版启用开关不可覆盖宿主偏好。
  return !pickers.has(op.kind) || Object.keys(op).length === 1
}

function acceptsTarget(action, body, fields) {
  const { game, task, workspace } = body
  if (!validGameId(game) || Object.hasOwn(body, 'path')) return false
  if (action === 'remote-mods') return acceptsRemote(body)
  if (!positiveId(task)) return false
  // 工作区键原样传输，注册表错误由宿主返回，并绑定当前 operationId。
  if (typeof workspace !== 'string') return false
  return acceptsWorkspace(action, body, fields)
}

function acceptsWorkspace(action, body, fields) {
  if (action === 'mods') return fields === 4 && acceptsOperation(body.operation)
  // 打开目录只凭不透明条目标识，页面不能把系统路径直接交给文件管理器。
  if (action !== 'mod-folder' || fields === 3) return fields === 3
  const { id } = body
  return fields === 4 && typeof id === 'string' && id.length > 0 && id.length <= 512 && !id.includes('/')
}

function validBody(action, body) {
  if (!boundedObject(body, limit)) return false
  if (action === 'save') return true
  const fields = Object.keys(body).length
  if (targets.has(action)) return acceptsTarget(action, body, fields)
  if (queries.has(action)) return fields === 1 && validGameId(body.source)
  return deployments.has(action) && acceptsDeployment(action, body, fields)
}

function acceptsDeployment(action, body, fields) {
  // 只核对路由与任务身份。版本对、部署模式及工作区取值由各自的原生请求类型解析。
  if (fields !== (action === 'deploy' ? 4 : 3) || !positiveId(body.taskId)) return false
  return validGameId(action === 'undeploy-retired' ? body.gameId : body.importer)
}

export function bindModManagement(contents, page, { root, chooseModSource, openPath, browserContext }) {
  const paths = windowPaths(contents, page, openPath)
  bindOperation(contents, { page, channel: 'ssmt4:mod-management', denied: unavailable }, (event, action, ...args) => {
    const hasBody = action !== 'read'
    if (hasBody ? args.length !== 1 || !validBody(action, args[0]) : args.length !== 0)
      return unavailable
    const [body] = args
    // 保存设置的任意字段不能冒充游戏或任务标识，只有这些动作已经核实了身份。
    const target = targets.has(action) ? body : undefined
    const kind = target?.operation?.kind
    const cover = action === 'mods' && kind === 'cover'
    const choosing = action === 'mods' && pickers.has(kind)
    // 对象预算限制遍历开销，序列化后另按 UTF-8 字节执行 stdin 上限。
    const input = hasBody && !choosing ? JSON.stringify(body) : undefined
    if (input !== undefined && Buffer.byteLength(input) > limit) return oversized
    return {
      module: 'mod_management', event: action, code: 'MOD_MANAGEMENT', gameId: target?.game, taskId: target?.task,
      polling: cover || queries.has(action) || ['list', 'sources', 'catalog', 'details', 'description'].includes(kind),
      skip: skipReply,
      failure: error => ({ message: error.notice ?? (error?.native ? error.message : failure) }),
      run: async operationId => {
        let payload = input
        // 路径由主进程选择并注入 stdin，页面没有直接导入任意路径的权限。
        if (choosing) {
          const path = await paths.choose(event, chooseModSource, kind)
          if (path === null) return null
          if (!path) return unavailable
          // 目录选择附上当前档案上下文，由宿主判断所选工作区是否需要读取偏好。
          const context = kind === 'import' ? browserContext?.() : undefined
          payload = JSON.stringify({ ...body, operation: { kind, path, ...context } })
          if (Buffer.byteLength(payload) > limit) return oversized
        }
        const reply = await requestNative(root, ['ui-mod-management', action], { input: payload, maxBuffer: 8 * 1024 * 1024 }, operationId)
        if (action === 'remote-mods') return remoteReply(kind, reply)
        if (cover && typeof reply?.error !== 'string' && typeof reply?.image !== 'string') throw new Error('MOD_MANAGEMENT_REPLY_INVALID')
        if (typeof reply?.error === 'string' || !['mod-folder', 'open-mod-assets'].includes(action)) return reply
        // Rust 已按登记任务核对目录句柄；只转发助手回执，不接收页面路径。
        return await paths.openApproved(event, reply?.path, 'MOD_DIRECTORY_OPEN_FAILED') ? reply : unavailable
      },
    }
  })
}
