import type { MetadataItem, MetadataStatus } from '../desktop/metadata'

export const resourceBusyReason = 'dataRecovery.reason.resourceBusy'

export const volumeReasons = {
  STORAGE_VOLUME_CHANGED: 'dataRecovery.reason.volumeChanged',
  STORAGE_VOLUME_UNAVAILABLE: 'dataRecovery.reason.volumeUnavailable',
  STORAGE_VOLUME_UNVERIFIED: 'dataRecovery.reason.volumeUnverified',
} as const

// 未登记的宿主代码留给调用方处理，不当作已知的存储卷状态。
export function volumeReason(code: unknown) {
  if (typeof code === 'string' && Object.hasOwn(volumeReasons, code))
    return volumeReasons[code as keyof typeof volumeReasons]
}

// 用于分组展示锁等待原因。自动复查资格单独由宿主给出。
export function isResourceBusy(item: { state: string, reason?: string | null }) {
  return item?.state === 'runtime-pending' && item.reason === resourceBusyReason
}

interface StartupNotices { reason?: string | null, profileIssue?: string }

// 启动提示没有可执行的恢复动作，也不属于 Rust 的可信记录。
function startupNotice(id: string, reason: string): MetadataItem {
  return { id, kind: 'metadata', key: 'startup', state: 'unavailable', fields: [], generation: 0, actions: [], reason }
}

// 保留宿主报告的原始模式和项目，独立的档案错误在后续复查时仍需展示。
export function withStartupNotices(status: MetadataStatus, { reason, profileIssue }: StartupNotices): MetadataStatus {
  const notices: MetadataItem[] = []
  if (status.mode === 'normal' && reason) notices.push(startupNotice('startup', reason))
  if (profileIssue === 'dataRecovery.reason.profileViewUnavailable' || profileIssue === 'dataRecovery.reason.profileInUse') {
    notices.push(startupNotice('profile-view', profileIssue))
  }
  return notices.length ? { ...status, startupNotices: notices } : status
}
