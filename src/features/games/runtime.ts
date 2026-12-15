import { gameEnvironments, gameRuntimeDefaults as bundled } from '../../shared/runtimeDeclarations.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'

const defaults = runtimeResource('gameRuntimeDefaults', bundled)
export type GameRuntime = typeof defaults

// 桌面助手共用这份缺省值，各游戏草稿独占子对象以便独立编辑。
export function runtimeDefaults(): GameRuntime {
  return structuredClone(defaults)
}

// 模式 ID 与执行协议独立，切换运行环境不会改写其他设置字段。
const environmentRegistry = runtimeResource('gameEnvironments', gameEnvironments)

export function declaredRuntimeMode(mode: string) {
  return Object.hasOwn(environmentRegistry.modes, mode) ? environmentRegistry.modes[mode] : undefined
}

export function runtimeProtocol(runtime: GameRuntime) {
  return declaredRuntimeMode(runtime.mode)?.protocol
}

export const runtimeModes: { value: string, label: string, params?: Record<string, string | number> }[] = Object.entries(environmentRegistry.modes).map(([value, item]) => ({ value, label: item.label }))
