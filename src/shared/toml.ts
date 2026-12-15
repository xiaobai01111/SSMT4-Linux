/// <reference types="vite/client" />
import { parse } from 'smol-toml'

// Vite 在构建时内联文本。Electron 与独立测试从安装目录读取同名文件。
const bundled = import.meta.env?.MODE
  ? import.meta.glob<string>(['./*.toml', '../assets/router/*.toml'], {
      eager: true, query: '?raw', import: 'default',
    })
  : undefined

// glob 的键以本模块为起点，传给主进程和错误报告的文件名以安装目录为起点。
function bundledText(file: string, sources: Record<string, string>) {
  const key = file.startsWith('src/shared/') ? file.replace('src/shared/', './') : file.replace('src/', '../')
  const text = sources[key]
  if (text === undefined) throw new Error(`缺少配置 ${file}`)
  return text
}

const limit = 1 << 20

// Node 的 statfs 不提供挂载标志。按已打开句柄的挂载 ID 查询，不能用路径前缀或 0444 代替只读挂载。
function mountId(fs: typeof import('node:fs'), fd: number) {
  const info = fs.readFileSync(`/proc/self/fdinfo/${fd}`, 'utf8')
  return /^mnt_id:\s*(\d+)$/m.exec(info)?.[1]
}

// 仅接受与随包 Electron 同一只读挂载的共享文件。开发工具和独立脚本仍要求单一链接。
function sharedInstallation(fs: typeof import('node:fs'), fd: number) {
  const url = process.getBuiltinModule('node:url')!
  if (url.pathToFileURL(process.execPath).href !== new URL('../../runtime/electron', import.meta.url).href) return false
  const id = mountId(fs, fd)
  if (!id) return false
  const executable = fs.openSync('/proc/self/exe', fs.constants.O_RDONLY)
  try {
    if (mountId(fs, executable) !== id) return false
    const entry = fs.readFileSync('/proc/self/mountinfo', 'utf8').split('\n').find(line => line.startsWith(id + ' '))
    return entry?.split(' ', 6)[5]?.split(',').includes('ro') === true
  } finally {
    fs.closeSync(executable)
  }
}

// 先检查句柄再按已核对的大小读取，防止文件在检查之后被替换或不断增长。
function installedText(fs: typeof import('node:fs'), fd: number) {
  const stat = fs.fstatSync(fd)
  if (!stat.isFile() || stat.size > limit) throw new Error('配置必须是普通文件且不超过 1 MiB')
  if (stat.nlink !== 1 && !(stat.nlink > 1 && sharedInstallation(fs, fd))) throw new Error('配置必须是独立普通文件或只读随包文件')
  const bytes = new Uint8Array(stat.size + 1)
  let size = 0
  while (size < bytes.length) {
    const count = fs.readSync(fd, bytes, size, bytes.length - size, null)
    if (!count) break
    size += count
  }
  if (size !== stat.size) throw new Error('读取过程中配置文件大小发生变化')
  return new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, size))
}

// 路径已经过入口校验。以固定的上一层目录为锚点逐层打开，拒绝目录及文件链接。
function readConfigText(file: string) {
  if (bundled && file.startsWith('src/')) return bundledText(file, bundled)
  const fs = process.getBuiltinModule('node:fs')!
  const { O_NOFOLLOW, O_RDONLY, O_DIRECTORY, O_NONBLOCK } = fs.constants
  const parts = file.split('/')
  const base = import.meta.url
  const handles: number[] = []
  try {
    for (const [index, part] of parts.entries()) {
      const parent = handles.at(-1)
      const path = parent === undefined ? new URL('../../' + part, base) : `/proc/self/fd/${parent}/${part}`
      const leaf = index === parts.length - 1
      const fd = fs.openSync(path, O_RDONLY | O_NOFOLLOW | (leaf ? O_NONBLOCK : O_DIRECTORY))
      handles.push(fd)
      if (leaf) return installedText(fs, fd)
    }
    throw new Error('缺少配置文件名')
  } finally {
    for (const fd of handles.reverse()) fs.closeSync(fd)
  }
}

// 与宿主保持相同的数据类型，避免日期、非有限数字和原型属性跨进程传递。
function check(value: unknown) {
  if (Array.isArray(value)) return value.forEach(check)
  if (value instanceof Date || (typeof value === 'number' && !Number.isFinite(value))) throw new Error('配置值类型无效')
  if (typeof value !== 'object' || !value) return
  for (const [key, item] of Object.entries(value)) {
    if (['__proto__', 'prototype', 'constructor'].includes(key)) throw new Error(`配置键无效 ${key}`)
    check(item)
  }
}

function readTable(file: string) {
  try {
    const source = readConfigText(file)
    if (new TextEncoder().encode(source).length > limit) throw new Error('配置文件过大')
    const data = parse(source)
    check(data)
    // 解析器返回空原型表，编辑器及 IPC 使用普通对象副本。
    return structuredClone(data)
  } catch (cause) {
    const detail = cause instanceof Error ? cause.message : String(cause)
    throw new Error(`读取 TOML 配置失败（${file}） ${detail}`, { cause })
  }
}

export function config<T>(file: string): T {
  if (!/^(src\/shared|src\/assets\/router)\/[\w-]+\.toml$/.test(file)) throw new Error(`配置路径无效 ${file}`)
  return readTable(file) as T
}

// 历史随包声明没有版号。新索引的三个分量与宿主一样使用无符号 64 位范围。
function runtimeVersion(value: unknown) {
  if (value === undefined) return
  if (typeof value !== 'string' || !/^(?:0|[1-9][0-9]{0,19})(?:\.(?:0|[1-9][0-9]{0,19})){2}$/.test(value)
    || value.split('.').some(part => BigInt(part) >= 2n ** 64n)) {
    throw new Error('Runtime/sources.toml 的 version 必须是规范的 major.minor.patch')
  }
  return value
}

// 只把索引中的相对路径交给读取器。每个模块占用独立文件，禁止点段、反斜杠和大小写别名。
function readModules() {
  const index = readTable('resource/Runtime/sources.toml')
  const { modules, distribution } = index
  if (index.abi !== undefined && index.abi !== 1) throw new Error('运行索引的 ABI 与主程序不兼容')
  if (Object.keys(index).some(key => !['version', 'modules', 'distribution', 'abi'].includes(key))
    || !modules || typeof modules !== 'object' || Array.isArray(modules)) {
    throw new Error('Runtime/sources.toml 必须登记有效的版本和模块索引')
  }
  const version = runtimeVersion(index.version)
  const data: Record<string, unknown> = {}
  const modulePaths: Record<string, string> = {}
  const paths = new Set<string>()
  // 信任策略随包分发，不能同时作为普通模块更新。
  const names = new Set<string>()
  for (const [key, path] of Object.entries(modules)) {
    if (!/^[\w-]{1,96}$/.test(key) || names.has(key.toLowerCase()) || typeof path !== 'string'
      || !/^(?:[\w-]{1,96}\/){1,8}[\w-]{1,96}\.toml$/.test(path) || paths.has(path.toLowerCase())) {
      throw new Error(`Runtime/sources.toml 模块名或路径无效、重复 ${key}`)
    }
    names.add(key.toLowerCase())
    paths.add(path.toLowerCase())
    const declaration = readTable('resource/Runtime/' + path)
    if (!Object.keys(declaration).length) throw new Error(`运行声明为空 ${path}`)
    modulePaths[key] = path
    data[key] = declaration
  }
  if (distribution !== undefined && (typeof distribution !== 'string'
    || !/^(?:[\w-]{1,96}\/){1,8}[\w-]{1,96}\.toml$/.test(distribution) || paths.has(distribution.toLowerCase()))) {
    throw new Error('Runtime/sources.toml 随包信任声明的路径无效')
  }
  return { version, modulePaths, data }
}

// 桌面渲染器使用宿主快照，独立网页预览使用构建时的模块索引。
export interface RuntimeSnapshot {
  // 旧安装的宿主可以显式返回空版本，构建产物沿用缺省字段。
  version?: string | null
  modulePaths: Record<string, string>
  data: Record<string, unknown>
}
type Snapshot = RuntimeSnapshot
type RuntimeWindow = typeof globalThis & { ssmt4Desktop?: { runtimeSnapshot?: () => Snapshot | null } }
declare const __SSMT4_RUNTIME__: Snapshot
let snapshot: Snapshot | undefined

// 构建或开发配置重载时重新读取索引，不能复用前一次构建的缓存。
export function runtimeBuildData(): string {
  return JSON.stringify(installationSnapshot())
}

// 旧平铺文件不能覆盖索引缺失或安装不全的错误。
function installationSnapshot(): Snapshot {
  try {
    return readModules()
  } catch (cause) {
    const detail = cause instanceof Error ? cause.message : String(cause)
    throw new Error(`无法读取运行声明，请恢复资源。 ${detail}`, { cause })
  }
}

// Electron 和预览只采集一次同批声明，防止表单和默认值来自不同版本。
export function runtimeSnapshot(): Snapshot {
  snapshot ??= activeSnapshot()
  return snapshot
}

function activeSnapshot(): Snapshot {
  const read = (globalThis as RuntimeWindow).ssmt4Desktop?.runtimeSnapshot
  if (read) {
    const active = read()
    if (!active?.modulePaths || !active.data) throw new Error('宿主没有交付本轮的运行声明，请重启应用')
    return active
  }
  return typeof __SSMT4_RUNTIME__ === 'undefined' ? installationSnapshot() : __SSMT4_RUNTIME__
}

// 只允许按索引中的自有名称读取，供界面编辑的副本不能改变其他调用者的默认值。
export function runtimeConfig<T>(name: string): T {
  const { data } = runtimeSnapshot()
  if (!Object.hasOwn(data, name)) throw new Error(`Runtime/sources.toml 缺少模块 ${name}，请恢复资源`)
  return structuredClone(data[name]) as T
}
