import type { GameLaunch, MigotoMode } from '../../features/games/launch.ts'
import type { GameRuntime } from '../../features/games/runtime.ts'
import type { StorageProtocol, StorageRecord } from './protocol.ts'

type Environment = GameLaunch['env']
type Scalar = string | number | boolean
type Field = Scalar | Environment | Fields
interface Fields { [key: string]: Field }
type Projection = { safe?: Field, hidden?: Field }
type Selection = { roles: Set<string>, scope?: string }
export type DraftRecord = StorageRecord<{ draft: Fields }>

// 草稿按现有版本白名单投影，不走会填充默认值的界面读取路径。
export function browserDraftRecords(runtime: GameRuntime, protocol: StorageProtocol, modes: Record<MigotoMode, unknown>) {
  const { object, invalid, sensitive, credentialKey, credentialUrl, same } = protocol
  // 结构样例只验证已有字段的形状，不用来补齐部分旧草稿。
  const shape = {
    info: { configName: '', displayName: '', icon: '', cover: '', backgroundType: '', image: '', video: '', fit: '', loop: true, muted: true },
    launch: { executable: '', args: '', cwd: '', preScript: '', postScript: '', prefix: '', systemPicker: true, forceRenderer: false, migotoEnabled: false, migotoMode: '', env: [] },
    runtime,
  }

  // 识别具名参数与变量赋值，不把普通命令文本当作通用密钥库。
  function privateCommand(text: string) {
    return (text.match(/[^\s]+/g) ?? []).some(token => {
      const part = token.replace(/^['"]+|['"]+$/g, '')
      const [name = ''] = part.split(/[=:]/, 1)
      return (part.startsWith('-') || /[=:]/.test(part)) && credentialKey(name)
    })
  }

  function environmentRow(input: unknown) {
    // 环境变量保留名称和值的配对，不能把形状异常的旧条目混入可信对象。
    const row = object(input)
    if (Object.keys(row).length !== 2 || typeof row.key !== 'string' || typeof row.value !== 'string') throw invalid()
    return { key: row.key, value: row.value }
  }

  function environment(input: unknown, roles: Set<string>) {
    if (!Array.isArray(input)) throw invalid()
    const safe: Environment = [], hidden: Environment = []
    for (const inputRow of input) {
      const row = environmentRow(inputRow)
      const target = credentialKey(row.key) || credentialUrl(row.value) ? hidden : safe
      target.push(row)
    }
    if (hidden.length) roles.add('environment')
    // 显式空列表与含有秘密但没有可归档项的列表含义不同。
    return { safe: hidden.length && !safe.length ? undefined : safe, hidden: hidden.length ? hidden : undefined }
  }

  function isCommand(scope: string | undefined, key: string) {
    return scope === 'launch' && ['args', 'preScript', 'postScript'].includes(key)
  }

  function credentialRole(text: string, command: boolean) {
    if (credentialUrl(text)) return command ? 'arguments' : 'fields'
    if (command && privateCommand(text)) return 'arguments'
  }

  // 类型与标量样例一致，投影不会引入其他结构。
  function matchesScalar(value: unknown, example: Scalar): value is Scalar {
    return typeof value === typeof example
  }

  function scalar(value: unknown, { example, command }: { example: Scalar, command: boolean }, roles: Set<string>): Projection {
    if (!matchesScalar(value, example)) throw invalid()
    if (typeof value === 'number' && (!Number.isFinite(value) || value < 0)) throw invalid()
    const role = typeof value === 'string' ? credentialRole(value, command) : undefined
    if (!role) return { safe: value }
    // 只将角色上报，带凭据的原值仅用于保持当前现场。
    roles.add(role)
    return { hidden: value }
  }

  function field(value: unknown, { example, key, scope }: { example: Field, key: string, scope?: string }, roles: Set<string>): Projection {
    if (Array.isArray(example)) return environment(value, roles)
    if (typeof example === 'object') return fields(value, example, { roles, scope: key })
    return scalar(value, { example, command: isCommand(scope, key) }, roles)
  }

  function fields(input: unknown, model: Fields, { roles, scope }: Selection) {
    // 未知字段不能猜测新版本的含义，整项报告不可读。
    const safe: Fields = {}, hidden: Fields = {}
    for (const [key, value] of Object.entries(object(input))) {
      const example = model[key]
      if (example === undefined || !Object.hasOwn(model, key)) throw invalid()
      const projected = field(value, { example, key, scope }, roles)
      if (projected.safe !== undefined) safe[key] = projected.safe
      if (projected.hidden !== undefined) hidden[key] = projected.hidden
    }
    return { safe, hidden: Object.keys(hidden).length ? hidden : undefined }
  }

  function validateImageInfo(input: unknown) {
    if (input === undefined) return
    const { backgroundType, fit } = object(input)
    const valid = (value: unknown, options: string[]) => value === undefined || typeof value === 'string' && options.includes(value)
    if (!valid(backgroundType, ['image', 'video']) || !valid(fit, ['cover', 'contain', 'fill'])) throw invalid()
  }

  function draft(text: string) {
    const input = object(JSON.parse(text))
    validateImageInfo(input.info)
    const mode = input.launch === undefined ? undefined : object(input.launch).migotoMode
    if (mode !== undefined && (typeof mode !== 'string' || !Object.hasOwn(modes, mode))) throw invalid()
    const roles = new Set<string>()
    const { safe, hidden } = fields(input, shape, { roles })
    const value: DraftRecord = { formatVersion: 1, draft: safe }
    if (roles.size) value.needsConfiguration = [...roles].sort()
    return { value, hidden: hidden ?? {} }
  }

  // 合并只保留当前现场的秘密；可信副本不能提供秘密或清空它们。
  function addPrivate(target: Fields, hidden: Fields): Fields {
    for (const [key, value] of Object.entries(hidden)) {
      target[key] = mergeField(target[key], value)
    }
    return target
  }

  // 数组只能追加现场保留的变量，嵌套对象则逐层合并。
  function mergeField(current: Field | undefined, hidden: Field): Field {
    if (Array.isArray(hidden)) {
      if (current !== undefined && !Array.isArray(current)) throw invalid()
      return [...(current ?? []), ...hidden]
    }
    if (typeof hidden !== 'object') return hidden
    const nested = current ?? {}
    if (typeof nested !== 'object' || Array.isArray(nested)) throw invalid()
    return addPrivate(nested, hidden)
  }

  function encodeDraft(after: DraftRecord | null, raw: string | null) {
    const hidden = raw === null ? {} : draft(raw).hidden
    if (after === null) {
      // 无法只删除可归档字段来实现整个草稿的删除语义。
      if (Object.keys(hidden).length) throw sensitive()
      return null
    }
    const encoded = JSON.stringify(addPrivate(structuredClone(after.draft), hidden))
    // 合并后按正常读取重新投影，确认现场秘密不改变可信的公开值。
    if (!same(draft(encoded).value, after)) throw sensitive()
    return encoded
  }

  return { draft, encodeDraft }
}
