import { requestNative } from '../../transport/native.mjs'
import { applyResources } from '../../transport/streams.mjs'
import { validGameId } from '../frame.mjs'
import { bindOperation } from '../request.mjs'
import { windowPaths } from './paths.mjs'

const mib = 1024 * 1024

function resource(root, args, { id, input, maxBuffer = 16 * mib }) {
  return requestNative(root, ['resource-update', ...args], { maxBuffer, input }, id)
}

// 空参数读取快照，修改只传一个资源标识，列表顺序和当前项由 Rust 一起保存。
function validRequest(args, authorizedIds) {
  if (!args.length) return true
  const [action, id] = args
  if (args.length !== 2 || !validGameId(id)) return false
  return action === 'remove' || (['add', 'select'].includes(action) && authorizedIds.has(id))
}

async function artwork(root, args, id) {
  // 图像由原生端验证并编码，允许 32 MiB 原始位图对应的完整 Base64 帧。
  const reply = await resource(root, ['game-art', ...args], { id, maxBuffer: 44 * mib })
  if (typeof reply?.image !== 'string') throw new Error('游戏图像助手回执无效')
  return reply.image
}

export function bindHomeGames(contents, page, { root, log }) {
  let authorizedIds = new Set()
  // 图像读取独立于偏好写入，慢背景不能阻塞用户切换或离开页面。
  bindOperation(contents, { page, channel: 'ssmt4:game-resources' }, (_event, ...args) => {
    const [id, role] = args
    if (args.length && !(args.length === 2 && validGameId(id) && ['icon', 'background'].includes(role))) return null
    return {
      module: 'game_library', event: role ?? 'catalog', code: 'GAME_LIBRARY', gameId: id, polling: true,
      failure: args.length ? 'GAME_ARTWORK_READ_FAILED' : 'GAME_LIBRARY_READ_FAILED',
      run: async operationId => {
        if (args.length) return artwork(root, args, operationId)
        const { value: games, log: record } = await resource(root, ['games'], { id: operationId, maxBuffer: 8 * mib })
        if (!Array.isArray(games) || !games.every(entry => validGameId(entry?.id))) throw new Error('游戏库助手回执无效')
        // 只转发当前窗口确实收到过的标识。资源是否仍在登记由 Rust 在写入时核验。
        authorizedIds = new Set(games.map(game => game.id))
        if (record) void log(...record)
        return games
      },
    }
  })
  // 快速切页时，新页面的读取也须排在上一页已发出的写入之后。
  bindOperation(contents, { page, channel: 'ssmt4:home-games', serial: true }, (_event, ...args) => {
    if (!validRequest(args, authorizedIds)) return null
    const [action = 'dock_read', gameId] = args
    return {
      module: 'game_library', event: action, code: 'GAME_LIBRARY', gameId, polling: !args.length, quiet: true,
      failure: args.length ? 'HOME_GAMES_SAVE_FAILED' : 'HOME_GAMES_READ_FAILED',
      run: async operationId => {
        const command = ['ui-preferences', 'desktop-home-games', ...args]
        const { value: saved, log: record } = await requestNative(root, command, { maxBuffer: mib }, operationId)
        if (!Array.isArray(saved?.ids)) throw new Error('首页游戏助手回执缺少游戏列表')
        if (record) void log(...record)
        return saved
      },
    }
  })
}

// 只有选择镜像的动作可接收一个来源 ID；路径、URL 与提交号始终由原生端生成。
function accepts(action, args) {
  if (!['read', 'edit', 'check', 'apply', 'restore'].includes(action)) return false
  if (!args.length) return true
  return ['check', 'restore'].includes(action) && args.length === 1 && typeof args[0] === 'string' && args[0].length <= 128
}

export function bindResourceCheck(contents, page, { root, openConfig, log }) {
  // 私有凭据只在本窗口的串行通道内转发。过期判断和更新流程都由后端负责。
  const paths = windowPaths(contents, page, openConfig)
  let ticket
  // 两类更新的确认凭据独立保存在窗口主进程中。
  let runtimeTicket

  async function runtime(action, operationId) {
    if (action === 'runtime-check') {
      runtimeTicket = undefined
      const { commit, origin, digest, status, version, available } = await resource(root, [action], { id: operationId })
      if (available) runtimeTicket = [commit, origin, digest]
      return { status, preview: { version, available } }
    }
    // 路径和提交摘要只来自宿主响应，渲染器只请求固定动作。
    const proof = runtimeTicket
    if (action !== 'runtime-status') runtimeTicket = undefined
    if (action === 'runtime-apply' && !proof) return null
    const args = action === 'runtime-apply' ? [action, ...proof] : [action]
    return { status: await resource(root, args, { id: operationId }) }
  }

  async function run(action, { id, notify, event, operationId }) {
    const previous = ticket
    ticket = undefined
    if (action === 'edit') {
      // 打开动作只使用后端返回的位置。编辑器启动后重新请求一份回执。
      const path = await resource(root, ['edit-sources'], { id: operationId })
      if (!await paths.openApproved(event, path)) return
      action = 'read'
    }
    if (action === 'apply') return applyResources(root, previous, { id: operationId, notify })
    const args = ['desktop-' + action, ...(id ? [id] : [])]
    return resource(root, args, { id: operationId, input: action === 'read' ? previous : undefined })
  }

  function deliver(reply) {
    if (!reply?.value || typeof reply.value !== 'object') throw new Error('无效的资源回执')
    if (reply.ticket !== undefined && typeof reply.ticket !== 'string') throw new Error('无效的资源确认凭据')
    ticket = reply.ticket
    if (reply.log) void log(...reply.log)
    return reply.value
  }

  bindOperation(contents, { page, channel: 'ssmt4:resource-check', serial: true }, (event, action, ...args) => {
    if (!args.length && ['runtime-status', 'runtime-check', 'runtime-apply', 'runtime-rollback'].includes(action)) {
      return {
        module: 'resource_update', event: action, code: 'RESOURCE_CHECK', polling: action === 'runtime-status',
        failure: error => ({ message: error.message.slice(0, 2048) }),
        run: operationId => runtime(action, operationId),
      }
    }
    if (!accepts(action, args)) return null
    // 一次更新可能跨越页面导航，只向发起操作且仍获授权的文档转发进度。
    const notify = progress => {
      if (!paths.current(event)) return
      try {
        event.senderFrame.send('ssmt4:resource-progress', progress)
      } catch {
        // 渲染进程在投递时退出也不能中断原生发布。
        void log('WARNING', 'progress_delivery_failed', '资源更新进度未送达页面')
      }
    }
    let expected = false
    return {
      module: 'resource_update', event: action, code: 'RESOURCE_CHECK', polling: action === 'read', quiet: action !== 'edit',
      // 只由本次助手的私有回执决定是否需要故障诊断。
      skip: result => result === null || expected,
      failure: error => error?.native ? { message: error.message.slice(0, 2048) }
        : { message: 'RESOURCE_OPERATION_FAILED', errorCode: 'RESOURCE_OPERATION_FAILED' },
      onFailure: (detail, error) => ({ ...error?.snapshot, ...detail }),
      run: async operationId => {
        const reply = await run(action, { id: args[0], notify, event, operationId })
        if (reply === undefined) return null
        expected = reply?.expected === true
        return deliver(reply)
      },
    }
  })
}
