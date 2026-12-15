import { runtimeQuery } from './native.mjs'

export { LaunchError } from './native.mjs'

// 独立查询与正式启动使用同一份宿主环境合成逻辑。
export function launchEnvironment({ config, target }, files, inherited) {
  return runtimeQuery('environment', { profile: config, target, files, inherited })
}

// 在挂载清空宿主环境之前生成覆盖项，仅最终游戏命令使用。
export function dx12Environment(env, paths) {
  return runtimeQuery('dx12', { env, paths })
}
