import type { GameInfo } from '../features/games/info'
import type { GameLaunch } from '../features/games/launch'
import { runtimeConfig, runtimeSnapshot, type RuntimeSnapshot } from './toml.ts'

// 运行环境字段及分组由资源定义。类型只约束可保存的标量，不枚举组件或游戏。
type Scalar = boolean | string | number
type Runtime = { mode: string } & Record<string, Scalar | Record<string, Scalar>>
type Workspace = { mods: string, disabled: string, shaders: string, title: string, renderer: string, order: number }
type Status = { field: string, label: string, hint: string, shownFor?: Loader['protocol'][], legacy?: boolean }
// 依赖项的可编辑字段及验收提示由加载器声明选择。
export type DependencyPresentation = {
  label?: string
  literal?: string
  labelFrom?: 'importer' | 'loader' | 'source'
  choice?: 'library' | 'importer'
  option?: 'packageDirectory' | 'libraryDirectory' | 'dx12Library'
  manual?: 'file' | 'external'
  manualStatus?: string
  detail?: string
  releaseHint?: string
  pinned?: boolean
  card?: boolean
  activity?: boolean
  companion?: string
  supplementHint?: string
  verification?: {
    field: string[]
    label: string
    digest?: string
    hint?: string
    managedHint?: string
    companionHint?: string
  }
}
// 未注册的协议只允许展示状态，不能凭标签推断加载器能力。
interface Policy {
  statuses: Record<string, Status>
  unavailable: Record<Exclude<Loader['protocol'], 'importer'>, string>
  roles: Record<string, DependencyPresentation>
  modeHints: Partial<Record<Loader['protocol'], { hint: string, managedHint?: string, role?: string }>>
}

// 标识由资源声明，用户档案及下载任务据此查找对应的协议与工作区。
interface Loader {
  protocol: 'importer' | 'proxy' | 'adapter' | 'addon' | 'native'
  workspace: string
  graphicsApi: string
  required: string[]
  library: 'common' | 'native'
  libraryRoot: string
  manager: string
  navigation: string
  sequence: number
  order: number
  label: string
  prefix: string
  source: string
  tool: string
  config: string
  version: string
  slots: string[]
  bodyCwd: boolean
  directOnly: boolean
  // 这两个键描述在已校验的快照中读取的字段。
  argumentField: string
  pinField: string
}

// Electron 主进程从当前安装读取。表单与工具的动态字段由各自的校验器检查。
export const modulePaths: Record<string, string> = { ...runtimeSnapshot().modulePaths }
export const gameRuntimeDefaults = runtimeConfig<Runtime>('gameRuntimeDefaults')
export const gameRuntimeForm = runtimeConfig<unknown>('gameRuntimeForm')
export const gameProfileDefaults = runtimeConfig<{ info: GameInfo, launch: GameLaunch }>('gameProfileDefaults')
export const loaders = runtimeConfig<Record<string, Loader>>('loaders')
export const loaderPolicy = runtimeConfig<Policy>('loaderPolicy')
export const modWorkspaces = runtimeConfig<Record<string, Workspace>>('modWorkspaces')
export const toolSettings = runtimeConfig<{ tools: unknown[] }>('toolSettings').tools
// 库能力和显示字段经版本目录适配器投影，完整安装声明仍由宿主验证。
export const componentLibraries = runtimeConfig<unknown>('componentLibraries')
export const gameEnvironments = runtimeConfig<{
  default: string
  modes: Record<string, { label: string, protocol: 'windows' | 'native', component?: string }>
}>('gameEnvironments')

// 渲染器只收到参数名称。每款游戏的候选列表仍由启动助手返回。
function argumentTokens() {
  const delivered = runtimeSnapshot().data.gameArgumentTokens
  if (Array.isArray(delivered) && delivered.every(item => typeof item === 'string')) return delivered
  const policy = runtimeConfig<{
    arguments: Record<string, string>
    graphics: { components: { placeholder: string }[] }
  }>(gameEnvironments.default)
  return [
    '%command%',
    ...[...Object.keys(policy.arguments), ...policy.graphics.components.map(item => item.placeholder)]
      .map(name => '$' + '{' + name + '}'),
  ]
}

export const defaultArgumentTokens: string[] = argumentTokens()

// 持久化与界面共用默认值及枚举选项。
export interface ModPreferenceDeclaration {
  defaults: Record<string, string | boolean>
  options: Record<string, string[]>
}
export const modPreferences = runtimeConfig<ModPreferenceDeclaration>('modPreferences')
const websiteCatalog = runtimeConfig<unknown>('websiteCatalog')

// 该快照仅含 UI 元数据和通用模板，不含本地路径、用户配置或环境值。
export const runtimeDeclarations = {
  modulePaths, gameRuntimeDefaults, gameRuntimeForm, gameProfileDefaults, loaders, loaderPolicy, modWorkspaces, toolSettings, componentLibraries, gameEnvironments,
  modPreferences, websiteCatalog,
}


// 只交付渲染器使用的模块。原始 TOML 表形状可直接用于 runtimeConfig。
export function windowRuntimeSnapshot(): RuntimeSnapshot {
  const { modulePaths: paths, ...visible } = runtimeDeclarations
  const { data, version } = runtimeSnapshot()
  const modules = Object.keys(visible).map(name => [name, data[name]])
  return { version, modulePaths: paths, data: { ...Object.fromEntries(modules), gameArgumentTokens: defaultArgumentTokens } }
}
