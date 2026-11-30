import { executeNative as execute } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'
import { applyResources, resourceReply } from './resource-progress.mjs'

async function resourceCommand(root, id, ...args) {
  const { stdout } = await execute(helperPath(root), ['resource-update', ...args], { cwd: root, maxBuffer: 8 * 1024 * 1024 }, id)
  return resourceReply(stdout)
}

// 只有选择镜像的动作可接收一个来源 ID；路径、URL 与提交号始终由原生端生成。
function accepts(action, args) {
  if (!['read', 'edit', 'check', 'apply', 'restore'].includes(action)) return false
  if (!args.length) return true
  return ['check', 'restore'].includes(action) && args.length === 1 && typeof args[0] === 'string' && args[0].length <= 128
}

export function bindResourceCheck(contents, page, { root, openConfig, log }) {
  // 状态属于窗口，跨页面切换仍保有已确认的提交和本地版本。
  let state = { sources: [], configuration: '', local: {}, localGames: {} }
  let preview = null
  let pending = Promise.resolve()

  async function snapshot(operationId) {
    // 重新打开设置页或检测前都重新读取活动来源，用户编辑配置后即可生效。
    const status = await resourceCommand(root, operationId, 'desktop-status')
    state = {
      sources: status.sources, configuration: status.configuration, local: status.local.resources,
      localGames: status.localGames, missing: status.missing === true, directory: status.directory,
    }
    if (preview && (state.missing || !state.sources.some(item => item.key === preview.origin)
      || JSON.stringify(preview.package.resources) !== JSON.stringify(state.local))) preview = null
    const selected = state.sources.find(item => item.key === preview?.origin)?.id
    return { ...state, selected, preview }
  }

  async function run(action, { id, notify, operationId }) {
    if (action === 'read') return snapshot(operationId)
    const candidate = preview
    preview = null
    if (action === 'restore') return restore(id, operationId)
    if (action === 'edit') {
      // 编辑器路径只取自原生端；即使当前配置解析失败也能打开它。
      const path = await resourceCommand(root, operationId, 'edit-sources')
      const failure = await openConfig(path)
      if (failure) throw new Error(failure)
      return snapshot(operationId)
    }
    if (action === 'apply') return apply(candidate, notify, operationId)
    return check(id, operationId)
  }

  async function apply(candidate, notify, operationId) {
    // 完整提交与来源摘要一并核对，两者都来自成功的原生检测。
    if (!candidate?.available) return { ...state, preview, error: '请先检测资源。', errorCode: 'RESOURCE_CHECK_REQUIRED' }
    void log('INFO', 'apply_started', '开始应用已检测的资源更新')
    const result = await applyResources(root, candidate, notify, operationId)
    void log('INFO', 'apply_finished', result.changed ? '已发布新的资源' : '资源已是当前版本')
    // 保留已检测的仓库版本，清除该提交中现已核验完成的游戏待同步标记。
    const games = Object.fromEntries(Object.keys(candidate.games).map(folder => [folder, false]))
    preview = { ...candidate, games, package: result.package, available: false }
    return { ...await snapshot(operationId), changed: result.changed }
  }

  async function restore(id, operationId) {
    // 只有显式点击全量拉取才发出此命令；后端在资源锁内复核目录仍未就绪。
    void log('INFO', 'restore_started', '开始全量拉取丢失的资源')
    await resourceCommand(root, operationId, 'restore', ...(id ? [id] : []))
    const restored = await snapshot(operationId)
    if (restored.missing) throw new Error('资源目录仍未就绪。')
    void log('INFO', 'restore_finished', '全量拉取完成，资源已就绪')
    return { ...restored, changed: true }
  }

  async function check(id, operationId) {
    // 刷新列表再选择，避免把已经删除的镜像静默换成另一仓库。
    await snapshot(operationId)
    if (state.missing) return { ...state, preview }
    if (!state.sources.length) {
      void log('WARNING', 'no_sources', '没有可用来源，跳过资源检测')
      return { ...state, preview }
    }
    const source = id ? state.sources.find(item => item.id === id) : state.sources[0]
    if (!source) return { ...state, preview, error: '资源来源已变更，请重新检测。', errorCode: 'RESOURCE_SOURCE_CHANGED' }
    void log('INFO', 'check_started', '开始检测资源版本')
    preview = await resourceCommand(root, operationId, 'check', source.id)
    void log('INFO', 'check_finished', preview.available ? '检测到可更新资源' : '资源无需更新')
    return { ...state, local: preview.package.resources, selected: source.id, preview }
  }

  contents.ipc.handle('ssmt4:resource-check', (event, action, ...args) => {
    if (!authorizedFrame(contents, page, event) || !accepts(action, args)) return null
    const trace = operation(contents, { module: 'resource_update', event: action, code: 'RESOURCE_CHECK' }, action === 'read')
    // 确认只对本窗口最后一次成功的检测有效。失败后重新检测才能发布。
    // 一次更新可能跨越页面导航，只向发起操作且仍获授权的文档转发进度。
    const notify = progress => {
      if (contents.isDestroyed() || !authorizedFrame(contents, page, event)) return
      try {
        event.senderFrame.send('ssmt4:resource-progress', progress)
      } catch {
        // 渲染进程在投递时退出也不能中断原生发布。
        void log('WARNING', 'progress_delivery_failed', '资源更新进度未送达页面')
      }
    }
    pending = pending.then(async () => trace.success(await run(action, { id: args[0], notify, operationId: trace.id }), true)).catch(async error => {
      preview = null
      const detail = await trace.failure(error, {
        native: error.native, message: error.native ? error.message.slice(0, 2048) : '资源操作失败。',
        errorCode: error.native ? undefined : 'RESOURCE_OPERATION_FAILED',
      })
      if (action === 'apply' || action === 'restore') {
        // 可能已经提交了部分子项，重新读取磁盘后再反馈错误。
        const refresh = operation(contents, { module: 'resource_update', event: 'refresh_after_failure', code: 'RESOURCE_CHECK' }, true)
        try {
          return { ...await refresh.success(await snapshot(refresh.id)), ...detail }
        } catch (refreshError) {
          await refresh.failure(refreshError, { native: refreshError.native })
          return { ...state, local: {}, localGames: {}, preview, ...detail }
        }
      }
      return { ...state, preview, ...detail }
    })
    return pending
  })
}
