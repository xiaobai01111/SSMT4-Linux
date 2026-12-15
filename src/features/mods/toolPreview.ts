import { toolSettings as bundled } from '../../shared/runtimeDeclarations.ts'
import { isMigotoMode, loaderFor, type MigotoMode } from '../games/launch.ts'
import { runtimeField, runtimeResource } from '../../shared/runtimeResource.ts'
import type { ToolOptions, ToolSettings, ToolValue } from './migoto'

type Sections = Record<string, Record<string, string>>
type Choice = { id: string, label: string, value: ToolValue }
// 选项 ID 始终是 DOM 字符串。持久化值从声明回读，保留布尔 false 和数字 0。
export type ToolField = { key: string, label: string } & (
  | { type: 'select', default?: ToolValue, options: Choice[] }
  | { type: 'toggle', default: boolean }
  | { type: 'file' | 'directory', default: string, suffix?: string }
)

interface PreviewRow {
  section: string
  key: string
  field?: string
  values?: Record<string, string>
  inheritLanguage?: string
  fallback?: string
  windowsPath?: boolean
  copy?: string
}

// 协议决定工具表单，加载器标识决定草稿归属。多个加载器可共用表单而不共享用户设置。
interface ToolSpec {
  protocols: string[]
  fields: ToolField[]
  preview: PreviewRow[]
  managedBy?: string
  manualHint?: string
  hint?: string
  invalidHint?: string
  link?: string
}

// 一个输入框只接受一个本地路径。逗号会拆分路径，百分号可能触发宏展开。
// 空字符串沿用工具的私有目录，离线卷的存在性由启动前的宿主预检决定。
export function validToolPath(path: unknown, suffix?: string) {
  if (path === '') return true
  return typeof path === 'string' && path.startsWith('/') && path.trimEnd() === path
    && !/[\\:<>"|?*,%\p{Cc}]/u.test(path) && (!suffix || path.toLowerCase().endsWith(suffix.toLowerCase()))
}

function text(value: unknown) {
  if (typeof value !== 'string' || !value || /\p{Cc}/u.test(value)) throw new Error('toolSettings')
}

// 空选项专供“沿用模板”，显式选项的 ID 和底层值都必须唯一。
function validateOptions(field: Extract<ToolField, { type: 'select' }>) {
  const ids = new Set<string>(), values = new Set<ToolValue>()
  for (const { id, value, label } of field.options) {
    text(id)
    text(label)
    if (ids.has(id) || values.has(value)) throw new Error(field.key)
    if (!['boolean', 'number', 'string'].includes(typeof value)) throw new Error(field.key)
    ids.add(id)
    values.add(value)
  }
  if (!ids.size || (field.default !== undefined && !values.has(field.default))) throw new Error(field.key)
}

// 声明不能将预览节名、字段名解释为对象原型或附加的配置行。
function identifier(key: string) {
  text(key)
  if (!/^\w+$/.test(key) || Object.hasOwn(Object.prototype, key)) throw new Error(key)
  return key
}

function checkField(field: ToolField) {
  identifier(field.key)
  text(field.label)
  if (field.type === 'select') return validateOptions(field)
  if (field.type === 'toggle' && typeof field.default === 'boolean') return
  if (field.type === 'file' || field.type === 'directory') {
    if (field.suffix !== undefined) text(field.suffix)
    if (validToolPath(field.default, field.suffix)) return
  }
  throw new Error(field.key)
}

// 预览仅允许固定的单行值和已登记字段，不能把路径或未知环境文本拼接成额外的配置行。
function checkPreview(row: PreviewRow, keys: Set<string>) {
  identifier(row.section)
  identifier(row.key)
  if (row.field !== undefined && !keys.has(row.field)) throw new Error(row.field)
  if (row.fallback !== undefined) text(row.fallback)
  if (row.copy !== undefined) text(row.copy)
  for (const value of Object.values(row.values ?? {})) text(value)
}

function validateTool(spec: ToolSpec) {
  const keys = new Set<string>()
  for (const field of spec.fields) {
    checkField(field)
    if (keys.has(field.key)) throw new Error(field.key)
    keys.add(field.key)
  }
  for (const row of spec.preview) checkPreview(row, keys)
  if (spec.managedBy !== undefined) spec.managedBy.split('.').forEach(identifier)
}

// 一个配置可被多个协议共用。解析失败只影响工具面板，不创建任何默认草稿。
export function toolCatalog(specs: unknown) {
  const catalog = new Map<string, ToolSpec>()
  for (const spec of specs as ToolSpec[]) {
    validateTool(spec)
    for (const protocol of spec.protocols) {
      if (catalog.has(protocol)) throw new Error(protocol)
      catalog.set(protocol, spec)
    }
  }
  return catalog
}

function readCatalog() {
  // 桌面端与宿主使用同一次启动中的文件。读取失败时禁止混入浏览器预览的旧快照。
  try {
    return { catalog: toolCatalog(runtimeResource('toolSettings', bundled)) }
  } catch (cause) {
    return { error: cause instanceof Error ? cause.message : 'toolSettings' }
  }
}

const { catalog, error } = readCatalog()
export const toolIssue = error

export function toolFor(mode: MigotoMode) {
  return catalog?.get(loaderFor(mode).protocol)
}

// 仅检验宿主快照中是否存在对应受管依赖，不读取目录或执行资源表达式。
export function managedTool(spec: ToolSpec, importer: unknown) {
  return !spec.managedBy || Boolean(runtimeField(importer, spec.managedBy))
}

// 继承标记只存在于下拉框中。没有声明默认值的字段不写入草稿。
export function toolDefaults(spec: ToolSpec, saved?: ToolOptions) {
  const values: ToolOptions = { ...saved }
  for (const field of spec.fields) {
    if (field.default !== undefined && !Object.hasOwn(values, field.key)) values[field.key] = field.default
  }
  return values
}

// 保存范围是整个游戏。离开某个工具面板后，依然检查未提交的路径。
export function invalidToolPaths(settings?: ToolSettings) {
  return Object.entries(settings ?? {}).some(([mode, options]) => {
    const spec = isMigotoMode(mode) && toolFor(mode)
    if (!spec || !options) return true
    return spec.fields.some(field => (field.type === 'file' || field.type === 'directory')
      && !validToolPath(options[field.key], field.suffix))
  })
}

// 普通选项只能从声明映射到预览文本。手动路径则按资源指定的路径格式展示，
// 需要副本的文件只展示副本名，不把玩家原件路径交给预览或写入配置。
function previewValue(row: PreviewRow, settings?: ToolOptions, language?: string) {
  if (!row.field) return row.fallback
  let value = settings?.[row.field]
  if (row.inheritLanguage && (value === undefined || value === row.inheritLanguage)) value = language
  if (value === '' || value === undefined) return row.fallback
  if (row.values && Object.hasOwn(row.values, String(value))) return row.values[String(value)]
  if (typeof value !== 'string' || !validToolPath(value)) return
  if (row.windowsPath) return 'Z:' + value.replaceAll('/', '\\')
  return row.copy
}

// 部分配置只在用户首次修改后才输出。没有覆盖值时不把表单上的默认选择当作写入请求。
export function toolSections(mode: MigotoMode, settings?: ToolOptions, language?: string): Sections {
  const sections: Sections = {}
  for (const row of toolFor(mode)?.preview ?? []) {
    const value = previewValue(row, settings, language)
    if (value === undefined) continue
    const fields = sections[row.section] ??= {}
    fields[row.key] = value
  }
  return sections
}

// 只展示允许用户编辑的键，磁盘上的编码和换行由宿主处理。
export function renderSections(sections: Sections) {
  const lines = []
  for (const [section, fields] of Object.entries(sections)) {
    lines.push('[' + section + ']')
    for (const [name, value] of Object.entries(fields)) lines.push(name + '=' + value)
  }
  return lines.length ? lines.join('\n') + '\n' : ''
}
