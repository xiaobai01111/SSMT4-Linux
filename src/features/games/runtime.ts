import defaults from '../../../electron/shared/game-runtime-defaults.json' with { type: 'json' }

export type GameRuntime = typeof defaults

// 桌面助手共用这份缺省值，各游戏草稿独占子对象以便独立编辑。
export function runtimeDefaults(): GameRuntime {
  return structuredClone(defaults)
}
