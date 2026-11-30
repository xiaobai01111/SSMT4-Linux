import { executeNative as execute } from '../shared/helper-error.mjs'
import { isAbsolute } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { validReleaseId } from '../downloads/download-center.mjs'
import { operation } from '../shared/operation.mjs'

const codes = { proton: 'ELECTRON_PROTON', dxvk: 'ELECTRON_DXVK', vkd3d: 'ELECTRON_VKD3D' }

function allowed(args, kind) {
  // 导入及解除登记只能通过 Proton 通道。
  if (kind !== 'proton' && ['import', 'forget'].includes(args[0])) return false
  if (args.length === 1) return ['local', 'remote', 'import'].includes(args[0])
  if (args.length === 2 && args[0] === 'forget') return typeof args[1] === 'string' && isAbsolute(args[1])
  if (args.length === 2 && args[0] === 'remote') return args[1] === '--refresh'
  return args.length === 2 && args[0] === 'remove' && validReleaseId(args[1])
}

async function inspect(root, args, { kind, id }) {
  // 首次复制模板时需要应用工作目录，后续的来源查询只读取用户资源。
  const { stdout } = await execute(helperPath(root), ['ui-' + kind, ...args], { cwd: root, maxBuffer: 64 * 1024 * 1024 }, id)
  return JSON.parse(stdout)
}

// 游戏启动时重读宿主登记，避免沿用界面打开时尚未被移除的旧目录。
export const readLocalVersions = (root, kind) => inspect(root, ['local'], { kind })

async function importDirectory(root, choose, id) {
  // 只有原生选择器能提供导入路径；取消返回空值并保留当前选择。
  const { canceled, filePaths } = await choose()
  if (canceled) return null
  if (filePaths.length !== 1) throw new Error('Proton 导入选择器回执无效')
  return inspect(root, ['import', filePaths[0]], { kind: 'proton', id })
}

export function bindVersions(contents, page, { root, choose, kind, log }) {
  const label = kind === 'proton' ? 'Proton' : kind.toUpperCase()
  const unavailable = label + ' 操作失败'
  // 通道共用命令分派，但一个版本库的修改不会锁住另一个版本库。
  let busy = false
  contents.ipc.handle('ssmt4:' + kind, async (event, ...args) => {
    if (!authorizedFrame(contents, page, event) || !allowed(args, kind)) return null
    const [action] = args
    const reading = ['remote', 'local'].includes(action)
    const trace = operation(contents, { module: kind, event: action, code: codes[kind] }, reading && args.length === 1)
    const command = { kind, id: trace.id }
    try {
      if (reading) {
        const value = await inspect(root, args, command)
        // 前端需要区分空版本库和损坏的回执，后者必须留下诊断。
        if (action === 'local' && !Array.isArray(value?.versions)) throw new Error('版本库回执缺少本地版本列表')
        if (action === 'remote') {
          // 来源失败仍保留该来源的旧目录。错误需要关联本次查询，不能把整个列表标成失败。
          const failed = value.filter(family => family.error)
          if (failed.length) {
            const detail = await trace.failure(new Error(failed.map(family => family.error).join(' · ')))
            if (detail.operationId) for (const family of failed) family.error += ' [诊断 ' + detail.operationId + ']'
            return { value }
          }
        }
        return trace.success({ value }, true)
      }
      // 清单和磁盘扫描可与下载并行；修改库或打开选择器期间拒绝重复操作。
      if (busy) {
        void log('WARNING', 'operation_busy', `未开始新操作：${label} 任务仍在进行`)
        return { error: '另一个 ' + label + ' 操作正在进行', errorCode: 'VERSION_LIBRARY_BUSY', errorParams: { kind: label } }
      }
      busy = true
      try {
        const value = action === 'import' ? await importDirectory(root, choose, trace.id) : await inspect(root, args, command)
        if (value !== null) void log('INFO', `${action}_finished`, `${label} 版本库操作已完成：${action}`)
        return { value }
      } finally {
        busy = false
      }
    } catch (error) {
      return trace.failure(error, {
        native: error.native, message: error.native ? error.message.slice(0, 2048) : unavailable,
        errorCode: error.native ? undefined : 'VERSION_LIBRARY_OPERATION_FAILED',
      })
    }
  })
}
