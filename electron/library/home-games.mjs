import { executeNative as execute } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame, validGameId } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

// 空参数读取快照，修改只传一个资源标识，列表顺序和当前项由 Rust 一起保存。
function validRequest(args, registered) {
  if (!args.length) return true
  const [action, id] = args
  if (args.length !== 2 || !validGameId(id)) return false
  return action === 'remove' || (['add', 'select'].includes(action) && registered.has(id))
}

// 路径来自同一份登记快照，只供展示；读取图像仍按 ID 和角色交给助手。
async function catalog(root, operationId) {
  const { stdout } = await execute(helperPath(root), ['resource-update', 'games'], { cwd: root, maxBuffer: 8 * 1024 * 1024 }, operationId)
  return JSON.parse(stdout).map(({ id, name, revision, iconPath, backgroundPath }) => ({
    id, name, revision, iconPath, backgroundPath, hasBackground: Boolean(backgroundPath),
  }))
}

async function artwork(root, { id, role }, operationId) {
  // 返回标准输出的原始字节，上限与原生游戏包的单文件限制相同。
  const { stdout } = await execute(helperPath(root), ['resource-update', 'game-art', id, role], {
    cwd: root, encoding: 'buffer', maxBuffer: 32 * 1024 * 1024,
  }, operationId)
  // 图像使用实际文件签名识别。只有明确允许的位图数据才进入页面。
  let mime
  if (stdout.subarray(0, 8).equals(Buffer.from('89504e470d0a1a0a', 'hex'))) mime = 'image/png'
  if (stdout.subarray(0, 3).equals(Buffer.from('ffd8ff', 'hex'))) mime = 'image/jpeg'
  if (stdout.toString('ascii', 0, 4) === 'RIFF' && stdout.toString('ascii', 8, 12) === 'WEBP') mime = 'image/webp'
  if (!mime) throw new Error('游戏图像助手回执缺少受支持的位图签名')
  return `data:${mime};base64,${stdout.toString('base64')}`
}

export function bindHomeGames(contents, page, { root, log }) {
  let pending = Promise.resolve()
  let registered = new Set()
  // 图像读取独立于偏好写入，慢背景不能阻塞用户切换或离开页面。
  contents.ipc.handle('ssmt4:game-resources', async (event, ...args) => {
    if (!authorizedFrame(contents, page, event)) return null
    const [id, role] = args
    if (args.length && !(args.length === 2 && validGameId(id) && ['icon', 'background'].includes(role))) return null
    const trace = operation(contents, { module: 'game_library', event: role ?? 'catalog', code: 'GAME_LIBRARY', gameId: id }, true)
    try {
      if (!args.length) {
        const games = await catalog(root, trace.id)
        // 新添加或切换的目标须来自本窗口最近成功读取的登记表。
        registered = new Set(games.map(game => game.id))
        void log('DEBUG', 'catalog_loaded', `游戏库登记项：${games.length}`)
        return trace.success(games)
      }
      return trace.success(await artwork(root, { id, role }, trace.id))
    } catch (error) {
      return trace.failure(error, { native: error.native, message: args.length ? '读取游戏图像失败。' : '读取游戏库失败。' })
    }
  })
  contents.ipc.handle('ssmt4:home-games', (event, ...args) => {
    if (!authorizedFrame(contents, page, event) || !validRequest(args, registered)) return null
    const [action = 'dock_read', gameId] = args
    const trace = operation(contents, { module: 'game_library', event: action, code: 'GAME_LIBRARY', gameId }, !args.length)
    // 快速切页时，新页面的读取也须排在上一页已发出的写入之后。
    pending = pending.then(async () => {
      const { stdout } = await execute(helperPath(root), ['ui-preferences', 'home-games', ...args], { cwd: root }, trace.id)
      const saved = JSON.parse(stdout)
      if (!Array.isArray(saved?.ids)) throw new Error('首页游戏助手回执缺少游戏列表')
      // 只在偏好写盘成功后记一次；读取快照和读取图标不产生日常运维日志。
      if (args.length) void log('INFO', `dock_${args[0]}`, `Dock 配置已保存，现有 ${saved.ids.length} 项`)
      return trace.success(saved, true)
    }).catch(error => trace.failure(error, {
      native: error.native, message: args.length ? '保存首页游戏失败。' : '读取首页游戏失败。',
    }))
    return pending
  })
}
