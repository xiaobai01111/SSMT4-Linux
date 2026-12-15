import { validVersionKind, validVersionStorage } from '../../shared/downloads.ts'
import { componentLibraries as bundled } from '../../shared/runtimeDeclarations.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'

// 展示层按同一声明渲染通用操作。宿主独立验证软件包、持久归属及实际写入授权。
const actions = ['local', 'remote', 'install', 'remove', 'import', 'forget'] as const
type VersionAction = typeof actions[number]

export interface VersionLibrary {
  id: string
  label: string
  navigation: string
  // 存储身份用于匹配既有任务及深链接，送入组件 IPC 的字段始终是公开 ID。
  storage: string
  actions: VersionAction[]
  setup?: boolean
}

function validAction(value: unknown): value is VersionAction {
  return actions.some(action => action === value)
}

function validLibrary(value: unknown): value is VersionLibrary {
  if (!value || typeof value !== 'object') return false
  const item = value as Record<string, unknown>
  const operations = item.actions
  // 标签可直接展示，其余字段不能跨越对象原型或进入翻译键中的非法分量。
  return validVersionKind(item.id) && validVersionStorage(item.storage)
    && typeof item.label === 'string' && Boolean(item.label) && new TextEncoder().encode(item.label).length <= 128
    && !Array.from(item.label).some(letter => /\p{Cc}/u.test(letter))
    && typeof item.navigation === 'string' && item.navigation.length <= 128
    && item.navigation.split('.').every(part => /^[a-zA-Z0-9-]+(?![\s\S])/.test(part))
    && Array.isArray(operations) && operations.every(validAction)
    && new Set(operations).size === operations.length && operations.length > 0
    && (operations.includes('local') || (operations.length === 1 && operations[0] === 'remote'))
    && (!operations.includes('install') || operations.includes('remote'))
    && (item.setup === undefined || typeof item.setup === 'boolean')
    && (!item.setup || operations.includes('local'))
}

function libraries(): VersionLibrary[] {
  // 从现有桌面快照或浏览器构建资源读取，缺失和空表都显式报错。
  const module = runtimeResource<{ libraries?: unknown }>('componentLibraries', bundled as { libraries?: unknown })
  const rows = module?.libraries
  // 两个别名不能指向同一实例，也不能占用另一个库的旧链接。
  if (!Array.isArray(rows) || !rows.length || !rows.every(validLibrary) || new Set(rows.map(row => row.id)).size !== rows.length
    || new Set(rows.map(row => row.storage)).size !== rows.length
    || rows.filter(row => row.setup).length > 1 || rows.some(row => row.id !== row.storage && rows.some(other => other.storage === row.id))) {
    throw new Error('运行资源 componentLibraries 声明无效，请恢复资源')
  }
  // 安装方式和路径属于同一份声明。界面只保留显示及请求所需字段。
  return rows.map(({ id, label, navigation, storage, actions, setup }) => ({ id, label, navigation, storage, actions, setup }))
}

export const versionLibraries = libraries()
export const versionLibrary = (id: string) => versionLibraries.find(item => item.id === id)
export const versionLibraryForStorage = (key: string) => versionLibraries.find(item => item.storage === key)
