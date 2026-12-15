import { requestNative } from '../../transport/native.mjs'
import { isAbsolute } from 'node:path'
import { windowPaths } from './paths.mjs'
import { validReleaseId } from '../frame.mjs'
import { bindOperation, observeOperation } from '../request.mjs'
import { validVersionKind } from '../../../src/shared/downloads.ts'

function allowed([kind, action, target, ...extra], length) {
  // 参数必须对应受控原生动作。组件是否存在及操作资格留给宿主重查。
  if (!validVersionKind(kind) || extra.length || length < 2) return false
  if (length === 2) return ['local', 'remote', 'import'].includes(action)
  if (action === 'forget') return typeof target === 'string' && isAbsolute(target) && !target.includes('\0')
  if (action === 'remote') return target === '--refresh'
  return action === 'remove' && validReleaseId(target)
}

async function forwardCatalog(contents, kind, polling, { value, references, diagnostic }) {
  if (!Array.isArray(value) || !Array.isArray(references)) throw new Error('远程目录回执无效')
  // 诊断引用只能指向实际携带错误文本的数组项，拒绝属性名和越界下标。
  if (!references.every(index => Number.isSafeInteger(index) && index >= 0 && typeof value[index]?.error === 'string'))
    throw new Error('远程目录诊断位置无效')
  // 实际诊断号可能因轮询抑制而复用。只按宿主给出的序号回填，目录和诊断分开交付。
  const detail = await observeOperation(contents, {
    module: kind, event: 'remote_catalog', code: 'ELECTRON_VERSION_LIBRARY', polling, quiet: true,
    run: () => diagnostic ?? true,
  })
  if (detail?.operationId) for (const index of references) value[index].operationId = detail.operationId
  return { value }
}

export function bindVersions(contents, page, { root, choose }) {
  const paths = windowPaths(contents, page)
  bindOperation(contents, { page, channel: 'ssmt4:versions' }, (event, ...args) => {
    if (args.length === 1 && args[0] === 'catalog') {
      return {
        module: 'components', event: 'catalog', code: 'ELECTRON_VERSION_LIBRARY', quiet: true,
        run: async id => ({ value: await requestNative(root, ['ui-versions', 'catalog'], {}, id) }),
      }
    }
    if (!allowed(args, args.length)) return null
    const [kind, action] = args
    const reading = ['remote', 'local'].includes(action)
    const polling = reading && args.length === 2
    return {
      module: kind, event: action, code: 'ELECTRON_VERSION_LIBRARY', polling, quiet: reading,
      // 移除和解除登记以空值确认成功，只有导入选择器的空值表示取消。
      skip: reply => action === 'import' && reply?.value === null,
      failure: error => error?.native || error?.errorCode ? { message: error.message.slice(0, 2048) }
        : { message: 'VERSION_LIBRARY_OPERATION_FAILED', errorCode: 'VERSION_LIBRARY_OPERATION_FAILED' },
      run: async id => {
        const send = (...command) => requestNative(root, ['ui-versions', kind, ...command], { maxBuffer: 64 * 1024 * 1024 }, id)
        if (action === 'import') {
          // 原生宿主在对话框前核对声明，取得路径后在真正写入前再次核对。
          if (await send('can-import') !== true) throw new Error('版本库导入授权回执无效')
          // 宿主回执等待期间主文档可能已经卸载，选择器也会在返回时复核。
          if (!paths.current(event)) return { value: null }
          const path = await paths.choose(event, choose)
          if (!path) return { value: null }
          const value = await send('import', path)
          if (typeof value?.path !== 'string' || !isAbsolute(value.path) || typeof value?.added !== 'boolean')
            throw new Error('版本库导入回执无效')
          return { value }
        }
        const value = await send(...args.slice(1))
        if (action === 'remote') return forwardCatalog(contents, kind, polling, value)
        // 前端需要区分空版本库和损坏的回执，后者必须留下诊断。
        if (action === 'local' ? !Array.isArray(value?.versions) : value !== null)
          throw new Error('受管版本库回执无效')
        return { value }
      },
    }
  })
}
