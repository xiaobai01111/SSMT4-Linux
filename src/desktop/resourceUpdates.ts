import type { IpcFailureDetails } from './bridge'

// 运行声明的选中版本独立于普通清单，只有重新启动宿主才启用。
export type RuntimeUpdateAction = 'status' | 'check' | 'apply' | 'rollback'
export interface RuntimeUpdate {
  status: {
    // 由宿主判断随包来源是否支持在线更新。离线回滚独立判断。
    configured: boolean
    sourceError?: string
    worktree?: boolean
    version?: string
    rollback?: boolean
    held?: boolean
    restart?: boolean
    // 校验失败时版本来自随包声明，仍可尝试人工回滚或重新同步。
    verified?: boolean
    error?: string
  }
  // 完整提交确认凭据留在窗口桥内部。
  preview?: { version: string, available: boolean }
}

// 宿主按总索引规则与实际游戏内容给出逐项状态，页面只叠加本次传输进度。
type ResourceStatus = 'synced' | 'pending' | 'remoteNewer' | 'notRegistered' | 'localNewer' | 'notIndexed' | 'indexBlocked' | 'rolledBack'
export interface ResourceCheck extends IpcFailureDetails {
  sources: { id: string, name: string }[]
  configuration: string
  missing?: boolean
  directory?: string
  selected?: string
  // 跨 IPC 保留旧整数和点分版本的文本，避免大整数丢失精度。
  local?: Record<string, string>
  preview: { commit: string, remote: Record<string, string>, available: boolean, statuses: Record<string, ResourceStatus> } | null
  localGames?: Record<string, string>
  changed?: boolean
  restartRequired?: boolean
  runtimeConfigured?: boolean
  error?: string
}
