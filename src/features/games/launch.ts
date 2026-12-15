import { gameProfileDefaults as bundled, loaders, loaderPolicy as policy, modulePaths } from '../../shared/runtimeDeclarations.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'

// 来源说明必须来自活动桌面快照，构建时的路径只用于独立预览。
export const runtimePaths = runtimeResource('modulePaths', modulePaths)
const template = runtimeResource('gameProfileDefaults', bundled)
const registry = runtimeResource('loaders', loaders)
export const loaderPolicy = runtimeResource('loaderPolicy', policy)
export type MigotoMode = keyof typeof registry
export const isMigotoMode = (mode: unknown): mode is MigotoMode => typeof mode === 'string' && Object.hasOwn(registry, mode)
// 导航、模式选择和草稿恢复共享同一个经过自有键检查的集合。
export const loaderIds = Object.keys(registry).filter(isMigotoMode)
// 后端会逐项校验执行条件。前端在构造表单前先确认默认项存在，不能把残缺资源写入用户档案。
if (!isMigotoMode(template.launch.migotoMode)) throw new Error(`Runtime/${runtimePaths.gameProfileDefaults} 引用未登记的加载器`)
export const defaultMode: MigotoMode = template.launch.migotoMode
export function statusFor(id: string) {
  if (!Object.hasOwn(loaderPolicy.statuses, id)) throw new Error(`未登记的适配状态 ${id}`)
  return loaderPolicy.statuses[id]!
}

// 同一工作区可以有多个互不替代的配置。缺失条目不能改派到首项。
export function loaderFor(mode: MigotoMode) {
  if (!isMigotoMode(mode)) throw new Error(`未登记的加载器 ${mode}`)
  return registry[mode]!
}

// 配置只保存路径和原始文本；预览结果和界面状态都不属于导出格式。
export interface GameLaunch {
  executable: string
  args: string
  cwd: string
  preScript: string
  postScript: string
  prefix: string
  systemPicker: boolean
  forceRenderer: boolean
  migotoEnabled: boolean
  migotoMode: MigotoMode
  env: { key: string, value: string }[]
}

// 每个游戏和每次重置分别创建变量列表，避免草稿之间共享可变行。
export function launchDefaults(): GameLaunch {
  return structuredClone(template.launch) as GameLaunch
}
