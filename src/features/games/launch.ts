export type MigotoMode = 'dx11' | 'dx12' | 'zzmidx12' | 'wwmi-dx12'

// 配置只保存路径和原始文本；预览结果和界面状态都不属于导出格式。
export interface GameLaunch {
  executable: string
  args: string
  cwd: string
  preScript: string
  postScript: string
  prefix: string
  systemPicker: boolean
  migotoEnabled: boolean
  migotoMode: MigotoMode
  env: { key: string, value: string }[]
}

// 每个游戏和每次重置分别创建变量列表，避免草稿之间共享可变行。
export function launchDefaults(): GameLaunch {
  return { executable: '', args: '', cwd: '', preScript: '', postScript: '', prefix: '', systemPicker: true, migotoEnabled: false, migotoMode: 'dx11', env: [] }
}
