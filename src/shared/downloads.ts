// 下载中心的传输类型由桌面桥和页面共用，安装支持及缓存清理资格由 Rust 决定。
export type VersionKind = string
// 通信使用公开标识。登记与历史任务使用更短的持久身份，且要避开任务类别。
export const validVersionKind = (value: unknown): value is VersionKind => typeof value === 'string'
  && /^[a-z0-9][a-z0-9_-]{0,95}(?![\s\S])/.test(value) && value !== 'constructor' && value !== 'prototype'
const reservedStorage = new Set(['game', 'migoto', 'remote_mod', 'launcher_installer'])
export const validVersionStorage = (value: unknown): value is VersionKind =>
  validVersionKind(value) && value.length <= 48 && !reservedStorage.has(value)

// 未知归属独立计入容量，不增加一个可以显式请求的来源。
export const cacheSources = {
  download: 'cache.source.download', game_install: 'cache.source.gameInstall', proton: 'cache.source.proton', resource_updater: 'cache.source.resourceUpdater',
  logs: 'cache.source.logs',
} as const
export type CacheSource = keyof typeof cacheSources
export const validCacheSource = (value: unknown): value is CacheSource => typeof value === 'string' && Object.hasOwn(cacheSources, value)

const cleanupModes = ['selected', 'allUnused'] as const
export type CacheCleanupMode = typeof cleanupModes[number]
export const validCleanupMode = (value: unknown): value is CacheCleanupMode => cleanupModes.some(mode => mode === value)

export interface CachePolicy { enabled: boolean, limitGiB: number, retentionDays: number, onStartup: boolean }
const policyFields = ['enabled', 'limitGiB', 'retentionDays', 'onStartup'] as const satisfies readonly (keyof CachePolicy)[]
const uint32 = (value: unknown) => typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 0xffffffff

// 保存和回读采用相同的四项字段，缺失开关、扩展键及无法无损传给 u32 的值都应拒绝。
export function validCachePolicy(value: unknown): value is CachePolicy {
  if (!value || Object.getPrototypeOf(value) !== Object.prototype) return false
  const policy = value as Record<string, unknown>
  if (Reflect.ownKeys(policy).length !== policyFields.length || !policyFields.every(key => Object.hasOwn(policy, key))) return false
  const { enabled, limitGiB, retentionDays, onStartup } = policy
  return typeof enabled === 'boolean' && typeof onStartup === 'boolean' && uint32(limitGiB) && uint32(retentionDays)
}
