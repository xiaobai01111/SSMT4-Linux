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

// 只有协议约定的资源锁等待可以自动复查；其他运行等待照常展示。
export function isResourceBusy(item: { state: string, reason?: string | null }) {
  return item?.state === 'runtime-pending' && item.reason === resourceBusyReason
}
