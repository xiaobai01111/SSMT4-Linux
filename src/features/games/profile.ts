import { parse, stringify } from 'smol-toml'
import { infoDefaults, type GameInfo } from './info.ts'
import { isMigotoMode, launchDefaults, type GameLaunch } from './launch.ts'
import { runtimeDefaults, type GameRuntime } from './runtime.ts'
import { configPublicationNotice, handledFailure } from '../../diagnostics/operations.ts'

export interface GameProfile { info: GameInfo, launch: GameLaunch, runtime: GameRuntime }

export function profileDefaults(id: string, name: string): GameProfile {
  return { info: infoDefaults(id, name), launch: launchDefaults(), runtime: runtimeDefaults() }
}

export function profileKey(id?: string) {
  // 无工作区的网页预览独占一个键；配置名可编辑，不能作为真实游戏的存储标识。
  return 'ssmt4.game-settings.v1:' + (id === undefined ? 'preview' : 'game:' + id)
}

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value) || value instanceof Date) throw new Error('无效的配置对象')
  return value as Record<string, unknown>
}

function readSetting(fallback: unknown, input: unknown, strict: boolean): unknown {
  if (input === undefined) return fallback
  // 当前格式唯一的数组为游戏级环境变量。不合并行、不过滤值，也不接受非字符串。
  if (Array.isArray(fallback)) {
    if (!Array.isArray(input)) throw new Error('无效的环境变量列表')
    return input.map(row => mergeFields({ key: '', value: '' }, object(row), strict))
  }
  if (typeof fallback === 'object') return mergeFields(object(fallback), object(input), strict)
  if (typeof fallback !== typeof input) throw new Error('配置值类型不符')
  if (typeof input === 'number' && (!Number.isFinite(input) || input < 0)) throw new Error('无效的数值')
  return input
}

function mergeFields<T extends object>(defaults: T, input: Record<string, unknown>, strict: boolean): T {
  // 新文件包含未来版本的字段时拒绝替换草稿，旧版 JSON 快照仍按可编辑范围展示。
  if (strict && Object.keys(input).some(key => !Object.hasOwn(defaults, key))) throw new Error('配置包含未知字段')
  // 由默认模型枚举字段，导入文件不能添加对象原型或覆盖游戏身份。缺少字段按版本默认值补齐。
  return Object.fromEntries(Object.entries(defaults).map(([key, fallback]) =>
    [key, readSetting(fallback, Object.hasOwn(input, key) ? input[key] : undefined, strict)])) as T
}

// 与宿主 import-draft 的上限一致。选中文件时先查大小，避免在渲染进程中读入过大的文件。
const profileLimit = 8 * 1024 * 1024

export async function profileFileText(file: File) {
  if (file.size > profileLimit) throw new Error('游戏配置过大')
  return new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer())
}

export function profileToml(profile: GameProfile) {
  const text = stringify(profile)
  if (new TextEncoder().encode(text).length > profileLimit) throw new Error('游戏配置过大')
  return text
}

// 外部文件按正文识别格式。解析器的异常可能带有原文，不能把环境变量和脚本写入诊断。
export function parseProfile(source: string, defaults: GameProfile): GameProfile {
  const text = source.trimStart()
  const legacy = text.startsWith('{')
  let input: Record<string, unknown>
  try {
    input = legacy ? object(JSON.parse(text)) : parse(text)
  } catch {
    throw new Error('游戏配置格式无效')
  }
  if (!legacy && !Object.keys(input).length) throw new Error('游戏配置为空')
  return displayProfile(input, defaults, !legacy)
}

function displayProfile(input: Record<string, unknown>, defaults: GameProfile, strict = false): GameProfile {
  if (Object.keys(input).length && !Object.keys(defaults).some(key => Object.hasOwn(input, key))) {
    throw new Error('未找到游戏配置分组')
  }
  const profile = mergeFields(defaults, input, strict)
  // 背景类型还用于选择路径字段；拒绝未知键，不能将任意配置项用作媒体地址。
  if (!['image', 'video'].includes(profile.info.backgroundType) || !['cover', 'contain', 'fill'].includes(profile.info.fit)) {
    throw new Error('无效的背景设置')
  }
  if (!isMigotoMode(profile.launch.migotoMode)) {
    throw new Error('无效的 3DMigoto 模式')
  }
  return profile
}

export function readProfile(key: string, defaults: GameProfile) {
  // 编辑器和游戏库共用导入校验，旧配置缺字段时也使用同一套默认值。
  const raw = localStorage.getItem(key)
  return raw === null ? defaults : displayProfile(object(JSON.parse(raw)), defaults)
}

// 原始记录只作为宿主的并发校验凭据，不把扩展字段绑定到编辑控件。
export function profileSnapshot(value: unknown, defaults: GameProfile) {
  if (value === null) return { expected: null, profile: defaults }
  const expected = object(JSON.parse(JSON.stringify(value)))
  return { expected, profile: displayProfile(expected, defaults) }
}

// 只采纳实际保存的分配。表单为旧档案补上的默认项不代表用户已做选择。
export function hasLoaderAssignment(expected: ReturnType<typeof profileSnapshot>['expected']) {
  const launch = expected?.launch
  return !!launch && typeof launch === 'object' && Object.hasOwn(launch, 'migotoMode')
}

export async function readProfileSnapshot(id: string, defaults: GameProfile) {
  const reply = await window.ssmt4Desktop?.gameProfiles?.read(id)
  if (!reply) throw new Error('未收到游戏配置读取回执')
  if ('error' in reply) throw new Error(reply.error, { cause: reply })
  return profileSnapshot(reply.value, defaults)
}

export async function readDesktopProfile(id: string, defaults: GameProfile) {
  if (!window.ssmt4Desktop?.gameProfiles) return null
  const { expected, profile } = await readProfileSnapshot(id, defaults)
  return expected === null ? null : profile
}

type LaunchPatch = Partial<Pick<GameLaunch, 'migotoEnabled' | 'migotoMode' | 'forceRenderer'>>

export async function patchDesktopProfile(id: string, { base, defaults }: { base: GameProfile, defaults: GameProfile }, launch: LaunchPatch) {
  // 预期值只作并发校验，不发送封面等无关字段。成功或冲突都用宿主实际读取的档案刷新界面。
  const expected = { launch: base.launch, runtime: base.runtime }
  const reply = await window.ssmt4Desktop!.gameProfiles.patch(id, JSON.stringify({ expected, launch }))
  if ('error' in reply) {
    const notice = configPublicationNotice(reply)
    if (!notice) throw reply
    // 配置已发布但恢复凭据或目录尚未同步，不能重试带清理副作用的提交。
    const warning = handledFailure('profile_save', reply, { notice, gameId: id })
    const { profile, expected } = await readProfileSnapshot(id, defaults)
    return { profile, assigned: hasLoaderAssignment(expected), conflict: false, warning }
  }
  const { profile, conflict } = reply.value
  const saved = profileSnapshot(profile, defaults)
  return { profile: saved.profile, assigned: hasLoaderAssignment(saved.expected), conflict, warning: undefined }
}

export function profileFilename(name: string) {
  // download 属性只提供文件名，目录分隔符不能把导出写到配置名指定的位置。
  return (name.trim().replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_') || 'default') + '.toml'
}
