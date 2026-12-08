import { executeNative as execute, parseNativeReply } from '../shared/helper-error.mjs'
import { isAbsolute } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { bindOperation, observeOperation } from '../shared/business-ipc.mjs'

const kinds = ['data', 'config']
const options = { encoding: 'utf8', maxBuffer: 131072 }

function snapshot(raw) {
  const value = parseNativeReply(raw)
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
  if (action === 'cancel') return { state: await storageCommand(root, ['cancel'], id) }
  if (action === 'reset') return { state: await storageCommand(root, ['set', kind], id) }
  const state = await storageCommand(root, [], id)
  // 重启以刚从宿主读取的待迁移状态为准，不使用页面的旧快照。
  if (action === 'restart' && state.pending) await restart()
  if (action !== 'choose') return { state }
  // 目标必须来自当前窗口的原生选择器，渲染器无法构造任意文件路径交给助手。
  const selected = await choose(state.next[kind])
  if (selected.canceled) return { state, canceled: true }
  if (selected.filePaths.length !== 1) throw new Error('存储目录选择器回执无效')
  return { state: await storageCommand(root, ['set', kind, selected.filePaths[0]], id) }
}

async function reportMigration(contents, state) {
  // 上次迁移失败仍需返回旧布局；迁移与本次设置请求分开记账。
  const failure = await observeOperation(contents, {
    module: 'storage', event: 'migration', code: 'ELECTRON_STORAGE', polling: true,
    run: () => state.error ? { error: state.error } : true,
  })
  if (failure === true) return
  // 只更新可展示的原因和编号；迁移错误码与翻译参数仍来自原生快照。
  state.error = failure.error
  if (failure.operationId) state.operationId = failure.operationId
}

export function bindStorage(contents, page, settings) {
  // 目录选择和写入按用户点击顺序完成；取消系统选择器只返回当前快照。
  bindOperation(contents, { page, channel: 'ssmt4:storage', serial: true }, (_event, ...args) => {
    if (!allowed(args)) return null
    const [action] = args
    let canceled
    return {
      module: 'storage', event: action, code: 'ELECTRON_STORAGE', polling: action === 'read', skip: () => canceled,
      failure: error => ({
        message: error.native ? error.message.slice(0, 2048) : '存储操作失败。',
        errorCode: error.errorCode ?? (error.native ? undefined : 'STORAGE_OPERATION_FAILED'),
      }),
      run: async id => {
        const result = await change(args, settings, id)
        canceled = result.canceled
        await reportMigration(contents, result.state)
        return canceled ? { state: result.state } : result
      },
    }
  })
}
