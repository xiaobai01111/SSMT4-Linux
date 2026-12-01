// 桌面主进程和表单共用协议上限；写者仍独立校验收到的值。
export const logStorageLimits = {
  maxFileMiB: 64,
  maxFileAgeSeconds: 7776000,
  maxSessionMiB: 65536,
  maxFiles: 1024,
  maxTotalMiB: 65536,
  maxDays: 365,
} as const

export type LogStoragePolicy = Record<keyof typeof logStorageLimits, number> & {
  enabled: boolean
  compress: boolean
  rawGameCapture: boolean
}

const limits = Object.entries(logStorageLimits)

export function validLogStorageLimit(value: unknown, max: number): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= max
}

export function validLogStoragePolicy(value: unknown): value is LogStoragePolicy {
  if (!value || Object.getPrototypeOf(value) !== Object.prototype) return false
  const policy = value as Record<string, unknown>
  // 只检查固定的顶层字段，不遍历任意嵌套参数，也不接受扩展键。
  if (Reflect.ownKeys(policy).length !== limits.length + 3) return false
  if (!Object.hasOwn(policy, 'enabled') || typeof policy.enabled !== 'boolean') return false
  if (!Object.hasOwn(policy, 'compress') || typeof policy.compress !== 'boolean') return false
  if (!Object.hasOwn(policy, 'rawGameCapture') || typeof policy.rawGameCapture !== 'boolean') return false
  if (!limits.every(([key, max]) => Object.hasOwn(policy, key) && validLogStorageLimit(policy[key], max))) return false
  // 正大小上限也限定了压缩文件在历史查看器中的解压体积。
  return !policy.compress || policy.maxFileMiB !== 0
}
