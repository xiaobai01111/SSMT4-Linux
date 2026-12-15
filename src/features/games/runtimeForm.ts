import { gameRuntimeForm as declaration } from '../../shared/runtimeDeclarations.ts'
import { validVersionKind, type VersionKind } from '../../shared/downloads.ts'
import { versionLibraryForStorage } from '../runtime/versionLibraries.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'
import { declaredRuntimeMode, runtimeDefaults, runtimeModes, runtimeProtocol, type GameRuntime } from './runtime.ts'

type Scalar = string | number | boolean
type Condition = Record<string, Scalar | { not: Scalar }>
// 标签参数在展示时插值，选项持久化的值始终使用原始字符串。
type Choice = { value: string, label: string, params?: Record<string, string | number> }
type Toggle = { path: string, label: string, when?: Condition }
type Note = { text: string, when?: Condition }
// when 决定控件是否存在，enableWhen 决定能否编辑，两种条件都不会清空草稿。
export type RuntimeField = Toggle & { wide?: boolean | Condition, enableWhen?: Condition } & (
  | { control: 'text', numeric?: boolean, placeholder?: string }
  | { control: 'file' | 'directory', placeholder?: string }
  | { control: 'select', options: Choice[] }
  | { control: 'runtimeMode' }
  | { control: 'version', source?: VersionKind, runtimeComponent?: boolean, check?: Toggle }
  | { control: 'number', min: number, step: number | 'any' }
  | { control: 'check' }
)

interface Section {
  title: string
  when?: Condition
  fields: RuntimeField[]
  switches?: { title?: string, wide?: boolean, items: Toggle[] }[]
  notes?: Note[]
}

interface RuntimeForm {
  version: number
  // 同一个版本服务可以挂在不同的设置项上。scope 仅限制新选择，不改变旧档案。
  versions: Record<string, { manager: string, options: (Choice & { scope?: 'browser' | 'saved' })[] }>
  warnings: (Note & { title: string })[]
  panels: { group?: string, enableWhen?: Condition, sections: Section[] }[]
  footer: string
}

// 路径不能穿过原型、数组或函数。即使模板和用户配置有同名扩展属性，也不能改写其结构。
function ownerOf(current: unknown, key: string) {
  if (!key || ['prototype', 'constructor', '__proto__'].includes(key)) throw new Error(key)
  if (!current || typeof current !== 'object' || Array.isArray(current) || !Object.hasOwn(current, key)) throw new Error(key)
  return current as Record<string, unknown>
}

// 只允许访问已存在的标量。每次都从当前草稿寻址，重置游戏配置后不会写回旧对象。
function target(runtime: GameRuntime, path: string) {
  const keys = path.split('.')
  const key = keys.pop()!
  let current: unknown = runtime
  for (const part of keys) current = ownerOf(current, part)[part]
  const owner = ownerOf(current, key)
  const value = owner[key]
  if (!['string', 'number', 'boolean'].includes(typeof value)) throw new Error(path)
  return { owner, key, value: value as Scalar }
}

export function runtimeValue(runtime: GameRuntime, path: string) {
  return target(runtime, path).value
}

// 读写共用模板类型。禁止把表单的临时空数值写成 JSON null。
export function setRuntimeValue(runtime: GameRuntime, path: string, value: Scalar) {
  const item = target(runtime, path)
  if (typeof item.value !== typeof value || (typeof value === 'number' && !Number.isFinite(value))) throw new Error(path)
  item.owner[item.key] = value
}

// 仅支持字段相等、不等的合取。声明不包含任何 JS 表达式。
export function matchesRuntime(runtime: GameRuntime, rule?: Condition) {
  return !rule || Object.entries(rule).every(([path, condition]) => {
    const value = path === 'runtimeProtocol' ? runtimeProtocol(runtime) : runtimeValue(runtime, path)
    return typeof condition === 'object' ? value !== condition.not : value === condition
  })
}

// 技术名允许直接展示，翻译键仍由通用翻译器解析。
function label(text: string) {
  if (typeof text !== 'string' || !text.trim()) throw new Error('label')
}

function operand(test: Scalar | { not: Scalar }) {
  if (typeof test !== 'object') return test
  if (!test || Object.keys(test).length !== 1 || !Object.hasOwn(test, 'not')) throw new Error('not')
  return test.not
}

// 缺省表示无条件，空对象或不同类型的比较属于配置错误。
function checkRule(defaults: GameRuntime, when?: Condition) {
  if (when === undefined) return
  if (!when || typeof when !== 'object' || !Object.keys(when).length) throw new Error('when')
  for (const [path, test] of Object.entries(when)) {
    const value = path === 'runtimeProtocol' ? runtimeProtocol(defaults) : runtimeValue(defaults, path)
    if (typeof value !== typeof operand(test)) throw new Error(path)
  }
}

function checkChoices(options: Choice[], initial: string) {
  const seen = new Set<string>()
  for (const item of options) {
    label(item.label)
    if (typeof item.value !== 'string' || seen.has(item.value)) throw new Error(item.label)
    seen.add(item.value)
  }
  // 新档案的默认值必须是可显示选项，历史档案中已移除的值则在控件内保留。
  if (!seen.has(initial)) throw new Error(initial)
}

function checkSource(form: RuntimeForm, source: string, initial: string) {
  // 宿主只允许查询已登记的版本服务，其他桌面对象不能通过配置访问。
  if (!validVersionKind(source) || !Object.hasOwn(form.versions, source) || !versionLibraryForStorage(source)) throw new Error(source)
  const version = form.versions[source]!
  label(version.manager)
  checkChoices(version.options, initial)
  for (const { scope } of version.options) {
    if (![undefined, 'browser', 'saved'].includes(scope)) throw new Error(source)
  }
}

// 同一路径只能由一个控件编辑。分组开关和版本选择附带的开关也参与检查。
function registry(defaults: GameRuntime) {
  const seen = new Set<string>()
  return (field: Toggle, type: string) => {
    label(field.label)
    const initial = runtimeValue(defaults, field.path)
    if (typeof initial !== type || seen.has(field.path)) throw new Error(field.path)
    seen.add(field.path)
    checkRule(defaults, field.when)
    return initial
  }
}

type Context = { defaults: GameRuntime, form: RuntimeForm, register: ReturnType<typeof registry> }

// 最小值同时是清空数字框后的合法值，不能超出模板中声明的初始值。
function checkNumber(field: Extract<RuntimeField, { control: 'number' }>, initial: number) {
  const { min, step } = field
  if (!Number.isFinite(min) || min < 0 || initial < min) throw new Error(field.path)
  if (step !== 'any' && !(Number.isFinite(step) && step > 0)) throw new Error(field.path)
}

// 版本控件和它附带的开关分别绑定自己的模板字段。
function checkVersion(field: Extract<RuntimeField, { control: 'version' }>, initial: string, { form, register }: Context) {
  const library = field.runtimeComponent ? declaredRuntimeMode(runtimeDefaults().mode)?.component : field.source
  if (!library) throw new Error(field.path)
  checkSource(form, library, initial)
  if (field.check) register(field.check, 'boolean')
}

// 路径与单选项都按文本存档。选择器需要额外核对声明与默认值是否仍匹配。
function checkStrings(field: Exclude<RuntimeField, { control: 'number' | 'check' }>, context: Context) {
  const initial = String(context.register(field, 'string'))
  if (field.control === 'select') return checkChoices(field.options, initial)
  if (field.control === 'runtimeMode') return checkChoices(runtimeModes, initial)
  if (field.control === 'version') return checkVersion(field, initial, context)
  if (!['file', 'directory', 'text'].includes(field.control)) throw new Error(field.path)
  if (field.placeholder !== undefined) label(field.placeholder)
}

function checkField(field: RuntimeField, context: Context) {
  // 展开、锁定、隐藏均只作用于当前视图，不改变这些字段的导入或保存策略。
  checkRule(context.defaults, field.enableWhen)
  if (typeof field.wide !== 'boolean') checkRule(context.defaults, field.wide)
  if (field.control === 'check') return void context.register(field, 'boolean')
  if (field.control === 'number') return checkNumber(field, Number(context.register(field, 'number')))
  checkStrings(field, context)
}

// 说明段落和警告可共用条件，只有警告会产生通知。
function checkNote(note: Note, defaults: GameRuntime) {
  label(note.text)
  checkRule(defaults, note.when)
}

function checkSection(section: Section, context: Context) {
  label(section.title)
  checkRule(context.defaults, section.when)
  for (const note of section.notes ?? []) checkNote(note, context.defaults)
  for (const group of section.switches ?? []) {
    if (group.title !== undefined) label(group.title)
    for (const toggle of group.items) context.register(toggle, 'boolean')
  }
  for (const field of section.fields) checkField(field, context)
}

// 在创建控件前一次性核对所有引用，隐藏区域也必须可解析。
export function parseRuntimeForm(input: unknown, defaults = runtimeDefaults()) {
  const form = input as RuntimeForm
  if (form.version !== 1 || !form.panels.length) throw new Error('gameRuntimeForm')
  label(form.footer)
  const context = { form, defaults, register: registry(defaults) }
  for (const warning of form.warnings) {
    label(warning.title)
    checkNote(warning, defaults)
  }
  for (const panel of form.panels) {
    checkRule(defaults, panel.enableWhen)
    for (const section of panel.sections) checkSection(section, context)
  }
  return form
}

// 资源与模板均使用本次启动的快照。无效声明只在运行设置区域报告，不回退到其他版本的表单。
function loadRuntimeForm() {
  try {
    return { form: parseRuntimeForm(runtimeResource('gameRuntimeForm', declaration)) }
  } catch (cause) {
    return { error: cause instanceof Error ? cause.message : 'gameRuntimeForm' }
  }
}

export const runtimeForm = loadRuntimeForm()
