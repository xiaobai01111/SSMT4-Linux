// 这里只描述线上字段和可无损往返的整数。取值范围和字段间约束由写者提供。
const limitKeys = ['maxFileMiB', 'maxFileAgeSeconds', 'maxSessionMiB', 'maxFiles', 'maxTotalMiB', 'maxDays'] as const
const flags = ['enabled', 'compress', 'rawGameCapture'] as const

export type LogStorageLimits = Record<typeof limitKeys[number], number>
export type LogStoragePolicy = LogStorageLimits & Record<typeof flags[number], boolean>
export type LogStorageRules = { limits: LogStorageLimits, minCompressedFileMiB: number }
export type LogStorageForm = LogStorageRules & { policy: LogStoragePolicy }

function packet(value: unknown, fields: number): value is Record<string, unknown> {
  return !!value && Object.getPrototypeOf(value) === Object.prototype && Reflect.ownKeys(value).length === fields
}

function unsigned(value: unknown) {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

function limits(value: Record<string, unknown>) {
  return limitKeys.every(key => Object.hasOwn(value, key) && unsigned(value[key]))
}

// 不接受扩展键。数字字段的业务上限、允许压缩的大小都不在此处判定。
export function logStoragePacket(value: unknown): value is LogStoragePolicy {
  return packet(value, limitKeys.length + flags.length) && limits(value)
    && flags.every(key => Object.hasOwn(value, key) && typeof value[key] === 'boolean')
}

// 表单元数据不能混入实际保存的策略，读取旧的纯策略接口仍保持原来形状。
export function logStorageFormPacket(value: unknown): value is LogStorageForm {
  return packet(value, 3) && Object.hasOwn(value, 'policy') && logStoragePacket(value.policy)
    && Object.hasOwn(value, 'limits') && packet(value.limits, limitKeys.length) && limits(value.limits)
    && Object.hasOwn(value, 'minCompressedFileMiB') && unsigned(value.minCompressedFileMiB)
}
