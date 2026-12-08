import { infoDefaults, type GameInfo } from './info.ts'
import { launchDefaults, type GameLaunch } from './launch.ts'
import { runtimeDefaults, type GameRuntime } from './runtime.ts'

export interface GameProfile { info: GameInfo, launch: GameLaunch, runtime: GameRuntime }

export function profileDefaults(id: string, name: string): GameProfile {
  return { info: infoDefaults(id, name), launch: launchDefaults(), runtime: runtimeDefaults() }
}

export function profileKey(id?: string) {
  // 无工作区的网页预览独占一个键；配置名可编辑，不能作为真实游戏的存储标识。
  return 'ssmt4.game-settings.v1:' + (id === undefined ? 'preview' : 'game:' + id)
}

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('无效的配置对象')
  return value as Record<string, unknown>
}

function readSetting(fallback: unknown, input: unknown): unknown {
  if (input === undefined) return fallback
  // 当前格式唯一的数组为游戏级环境变量。不合并行、不过滤值，也不接受非字符串。
  if (Array.isArray(fallback)) {
    if (!Array.isArray(input)) throw new Error('无效的环境变量列表')
    return input.map(row => mergeFields({ key: '', value: '' }, object(row)))
  }
  if (typeof fallback === 'object') return mergeFields(object(fallback), object(input))
  if (typeof fallback !== typeof input) throw new Error('配置值类型不符')
  if (typeof input === 'number' && (!Number.isFinite(input) || input < 0)) throw new Error('无效的数值')
  return input
}

function mergeFields<T extends object>(defaults: T, input: Record<string, unknown>): T {
  // 由默认模型枚举字段，导入文件不能添加对象原型或覆盖游戏身份。缺少字段按版本默认值补齐。
  return Object.fromEntries(Object.entries(defaults).map(([key, fallback]) =>
    [key, readSetting(fallback, Object.hasOwn(input, key) ? input[key] : undefined)])) as T
}

export function parseProfile(json: string, defaults: GameProfile): GameProfile {
  const input = object(JSON.parse(json))
  if (Object.keys(input).length && !Object.keys(defaults).some(key => Object.hasOwn(input, key))) {
    throw new Error('未找到游戏配置分组')
  }
  const profile = mergeFields(defaults, input)
  // 背景类型还用于选择路径字段；拒绝未知键，不能将任意配置项用作媒体地址。
  if (!['image', 'video'].includes(profile.info.backgroundType) || !['cover', 'contain', 'fill'].includes(profile.info.fit)) {
    throw new Error('无效的背景设置')
  }
  if (!['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12'].includes(profile.launch.migotoMode)) {
    throw new Error('无效的 3DMigoto 模式')
  }
  return profile
}

export function readProfile(key: string, defaults: GameProfile) {
  // 编辑器和游戏库共用导入校验，旧配置缺字段时也使用同一套默认值。
  const raw = localStorage.getItem(key)
  return raw === null ? defaults : parseProfile(raw, defaults)
}

export async function readDesktopProfileRecord(id: string) {
  // 快捷操作仅修改 launch 中的指定字段，保留当前界面不认识的游戏元数据。
  const reply = await window.ssmt4Desktop?.gameProfiles?.read(id)
  if (!reply) return null
  if ('error' in reply) throw new Error(reply.error, { cause: reply })
  return reply.value === null ? null : object(reply.value)
}

export async function readDesktopProfile(id: string, defaults: GameProfile) {
  const record = await readDesktopProfileRecord(id)
  return record ? parseProfile(JSON.stringify(record), defaults) : null
}

export function profileFilename(name: string) {
  // download 属性只提供文件名，目录分隔符不能把导出写到配置名指定的位置。
  return (name.trim().replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_') || 'default') + '.json'
}
