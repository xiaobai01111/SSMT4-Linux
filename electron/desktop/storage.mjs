import { executeNative as execute } from '../shared/helper-error.mjs'
import { isAbsolute } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

const kinds = ['data', 'config']
const options = { encoding: 'utf8', maxBuffer: 131072 }

function snapshot(raw) {
  const value = JSON.parse(raw)
  const absolute = path => typeof path === 'string' && isAbsolute(path)
  // 路径、继承关系和当前布局都来自同一份 Rust 快照，缺字段时不能提交新的迁移。
  const valid = kinds.every(key => absolute(value.active?.[key]) && absolute(value.next?.[key])
    && (value.overrides?.[key] === null || absolute(value.overrides?.[key])))
  if (!valid || !absolute(value.active?.logs) || value.active.logs !== value.next?.logs
      || typeof value.pending !== 'boolean') throw new Error('存储位置回执无效')
  return value
}

async function storageCommand(root, args, id) {
  // 运行中的设置请求只修改索引，迁移留到所有文件句柄释放后执行。
  const { stdout } = await execute(helperPath(root), ['ui-storage', ...args], options, id)
  return snapshot(stdout)
}

function allowed(args) {
  const [action, kind] = args
  // 只有修改覆盖位置才收取存储类别；路径从不作为 IPC 参数传入。
  if (args.length === 1) return ['read', 'cancel', 'restart'].includes(action)
  return args.length === 2 && ['choose', 'reset'].includes(action) && kinds.includes(kind)
}

async function change([action, kind], { root, choose, restart }, id) {
  if (action === 'cancel') return storageCommand(root, ['cancel'], id)
  if (action === 'reset') return storageCommand(root, ['set', kind], id)
  const state = await storageCommand(root, [], id)
  // 重启以刚从宿主读取的待迁移状态为准，不使用页面的旧快照。
  if (action === 'restart' && state.pending) await restart()
  if (action !== 'choose') return state
  // 目标必须来自当前窗口的原生选择器，渲染器无法构造任意文件路径交给助手。
  const selected = await choose(state.next[kind])
  if (selected.canceled) return state
  if (selected.filePaths.length !== 1) throw new Error('存储目录选择器回执无效')
  return storageCommand(root, ['set', kind, selected.filePaths[0]], id)
}

export function bindStorage(contents, page, settings) {
  let queue = Promise.resolve()
  contents.ipc.handle('ssmt4:storage', (event, ...args) => {
    if (!authorizedFrame(contents, page, event) || !allowed(args)) return null
    // 目录选择和写入按用户点击顺序完成；取消系统选择器只返回当前快照。
    const [action] = args
    const trace = operation(contents, { module: 'storage', event: action, code: 'ELECTRON_STORAGE' }, action === 'read')
    queue = queue.then(async () => {
      const state = await change(args, settings, trace.id)
      // 上次迁移失败时仍需返回旧布局，供用户取消或重新选择。
      // 迁移与本次设置请求分开记账，保存失败诊断不阻断读取当前布局。
      const migration = operation(contents, { module: 'storage', event: 'migration', code: 'ELECTRON_STORAGE' }, true)
      if (state.error) {
        const failure = await migration.failure(new Error(state.error))
        state.error = failure.error
        if (failure.operationId) state.operationId = failure.operationId
      } else await migration.success(null)
      return trace.success({ state }, true)
    }).catch(error => trace.failure(error, {
      native: error.native, message: error.native ? error.message.slice(0, 2048) : '存储操作失败。',
      errorCode: error.errorCode ?? (error.native ? undefined : 'STORAGE_OPERATION_FAILED'),
      errorParams: error.errorParams,
    }))
    return queue
  })
}
