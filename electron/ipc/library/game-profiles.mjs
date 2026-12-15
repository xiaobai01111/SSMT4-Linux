import { bindOperation } from '../request.mjs'
import { positiveId, validGameId } from '../frame.mjs'
import { windowPaths } from './paths.mjs'
import { requestNative } from '../../transport/native.mjs'
import { launchGame } from '../../transport/streams.mjs'

const failure = 'GAME_PROFILE_UNAVAILABLE'
// 旧版资料可包含内嵌图像，保存限额须覆盖 Chromium 原有的本地存储容量。
const profileLimit = 8 * 1024 * 1024
const isLaunch = action => action === 'launch' || action === 'launch-publisher'
const unavailable = { error: failure, errorCode: failure }
const prefixActions = new Set(['open-prefix', 'backup-prefix', 'rebuild-prefix'])
// 草稿查询不写入游戏配置，也不需要等待其他配置写入。
const inspectionActions = new Set(['preview', 'paths', 'loader-check', 'import-draft'])
// 跨窗口保留已经发出的写入，后来的读取或启动必须等同一游戏的保存完成。
const writes = new Map()
// 编辑请求同时携带基线和草稿；单份档案的大小仍由宿主校验。
const writeLimits = new Map([['save', 20 * 1024 * 1024], ['patch', profileLimit]])
const sessionPhases = new Set(['starting', 'running', 'stopping', 'finishing'])
const validToken = token => typeof token === 'string' && token.length === 32 && /^[0-9a-f]{32}$/.test(token)

function validRequest([action, id, payload], count) {
  if (!validGameId(id)) return false
  if (action === 'read' || action === 'runtime-tokens' || action === 'launch' || action === 'session') return count === 2
  if (action === 'launch-publisher') return count === 3 && positiveId(payload)
  if (count !== 3 || typeof payload !== 'string') return false
  return validPayload(action, payload)
}

function validPayload(action, payload) {
  if (action === 'stop') return validToken(payload)
  if (prefixActions.has(action)) return Buffer.byteLength(payload) < 16 * 1024 && !payload.includes('\0')
  const limit = inspectionActions.has(action) ? profileLimit : writeLimits.get(action)
  return limit !== undefined && Buffer.byteLength(payload) <= limit
}

// 调用按稳定标识排队，不读取或缓存配置正文。失败回执不阻塞下一次传输。
function ordered(action, id, execute) {
  const prior = writes.get(id) ?? Promise.resolve()
  const result = prior.then(execute, execute)
  if (!writeLimits.has(action)) return result
  writes.set(id, result)
  return result.finally(() => { if (writes.get(id) === result) writes.delete(id) })
}

function runHelper(root, [action, game, payload], id, { writer, displaySize }) {
  const args = ['ui-game-profile', action === 'save' ? 'edit' : action, game]
  // 清除继承的会话变量。只有真实启动会公布本次桌面的日志管道和屏幕大小。
  const env = { SSMT4_RUNTIME_NODE: undefined, SSMT4_GAME_LOG_FD: undefined, SSMT4_GAME_DISPLAY_SIZE: undefined }
  if (!isLaunch(action)) return requestNative(root, args, { env, input: payload, maxBuffer: 2 * profileLimit }, id)
  if (action === 'launch-publisher') args.push(payload)
  if (writer) env.SSMT4_GAME_LOG_FD = '3'
  env.SSMT4_GAME_DISPLAY_SIZE = displaySize?.() || undefined
  return launchGame(root, args, { id, env, writer })
}

export function bindGameProfiles(contents, page, { root, openPath, run = runHelper, ...host }) {
  const paths = windowPaths(contents, page, openPath)
  bindOperation(contents, { page, channel: 'ssmt4:game-profile', denied: unavailable }, (event, ...args) => {
    if (!validRequest(args, args.length)) return unavailable
    const [action, id, payload] = args
    // 会话查询和终止只依赖 Rust 维护的运行状态，不必等待配置写入。
    const checkingSession = action === 'session'
    const inspecting = inspectionActions.has(action) || checkingSession
    return {
      module: 'game_profile', event: action, code: 'GAME_PROFILE_IPC', gameId: id,
      polling: action === 'read' || inspecting,
      skip: reply => reply === unavailable,
      // 原生原因原样交给现有错误映射。通道自身的拒绝和系统打开失败只返回固定标识。
      failure: cause => cause instanceof Error && !cause.notice
        ? { message: cause.message } : { message: cause.notice ?? failure, errorCode: cause.notice ?? failure },
      onFailure: (reply, cause) => isLaunch(action) && cause?.captureWarnings
        ? { ...reply, captureWarnings: cause.captureWarnings } : reply,
      run: async operationId => {
        const execute = () => run(root, [action, id, payload], operationId, host)
        const value = await (inspecting || action === 'stop' ? execute() : ordered(action, id, execute))
        // 运行中回执必须包含可回传的停止令牌，空闲回执不得保留旧令牌。
        if (checkingSession) {
          const valid = value?.phase === 'idle' ? value.token === undefined
            : sessionPhases.has(value?.phase) && validToken(value.token)
          if (!valid) throw new Error('游戏运行状态回执无效。')
        }
        // 系统只接收助手核实过的目录，不使用来自页面的草稿路径。
        if (action === 'open-prefix' && !await paths.openApproved(event, value?.path, 'GAME_PREFIX_OPEN_FAILED')) return unavailable
        return { value }
      },
    }
  })
}
