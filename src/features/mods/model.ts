import { browserStorageBridge, writeModPreferenceStorage } from '../storage/browser.ts'
import type { GameResource, IpcFailure } from '../../desktop/bridge'
import type { GameProfile } from '../games/profile'
import type { MigotoSnapshot } from './migoto'
import { webAddress } from '../../shared/web-address.ts'

/** Mod 管理页面的侧边栏分区标识。 */
export type ModSection = 'local' | 'remote' | 'settings'

/** 本地 Mod 列表状态筛选条件。 */
export type LocalModFilter = 'all' | 'enabled' | 'disabled'

/** 本地 Mod 列表排序方式。 */
export type LocalModSort = 'name' | 'status'

/** 远程 Mod 来源标识。 */
export type RemoteModSource = 'gamebanana' | 'github'

/** 远程 Mod 列表排序方式。 */
export type RemoteModSort = 'latest' | 'downloads' | 'likes'

/** 远程 Mod 列表检索与排序条件。 */
export interface RemoteModQuery {
  query: string
  category: string
  sort: RemoteModSort
  source?: RemoteModSource | 'all'
}

export type RemoteModProvider = 'gamebanana' | 'nexus'

export interface RemoteModSites {
  available: boolean
  providers: RemoteModProvider[]
  websites: Record<string, string>
  nexus: { configured: boolean | null, accountUrl: string } | null
}

export interface RemoteModImage { thumbnail: string, preview?: string }

export interface RemoteModItem {
  id: number
  name: string
  author: string | null
  category: string | null
  url: string
  image?: RemoteModImage
}

export interface RemoteModPage { items: RemoteModItem[], more: boolean }
export interface RemoteModDetails { name: string, files: { id: number, name: string, size: number, url?: string }[] }

/** 目录与账号由来源服务管理；附件下载走公共下载中心。 */
export interface RemoteModBridge {
  sources(game: string): Promise<RemoteModSites | IpcFailure>
  catalog(game: string, provider: RemoteModProvider, query: string, page: number): Promise<RemoteModPage | IpcFailure>
  /** 图片来自站点媒体字段；作者正文可能含标记，不得直接作为 HTML 渲染。 */
  description(game: string, provider: RemoteModProvider, item: number): Promise<{ description: string, images: RemoteModImage[] } | IpcFailure>
  details(game: string, provider: RemoteModProvider, item: number): Promise<RemoteModDetails | IpcFailure>
  nexusToken(game: string, token: string | null): Promise<boolean | IpcFailure>
}

/** 本地 Mod 列表检索与排序条件。 */
export interface LocalModQuery {
  query: string
  filter: LocalModFilter
  sort?: LocalModSort
}

/** 属于 Mod 管理页面自身的持久化偏好设置（独立于 3DMigoto 管理）。 */
export interface ModPreferences {
  defaultFilter: LocalModFilter
  localSort: LocalModSort
  showModDetails: boolean
  autoEnableOnImport: boolean
  confirmBatchDisable: boolean
  defaultRemoteSource: RemoteModSource
  defaultRemoteSort: RemoteModSort
  autoEnableRemoteInstall: boolean
  organizeByCategory: boolean
}

/** 单个本地 Mod 条目的前端展示结构。 */
export interface LocalModEntry {
  id: string
  name: string
  relativePath: string
  enabled: boolean
  actionable?: boolean
  category?: string
  author?: string
  version?: string
  description?: string
  updatedAt?: string
  size?: number
}

/** 单个远程 Mod 条目的前端展示结构。 */
export interface RemoteModEntry {
  id: string
  name: string
  summary: string
  author: string
  category: string
  source: RemoteModSource | string
  downloads: number
  likes: number
  updatedAt: string
  version?: string
  websiteUrl?: string
  downloadUrl?: string
  size?: number
  downloaded?: boolean
  installed?: boolean
}

/** 单款游戏在 Mod 管理页的汇总视图模型。 */
export interface GameModSummary {
  game: GameResource
  displayName: string
  importer?: MigotoSnapshot['importers'][number]
  migotoEnabled: boolean
  runtimeMode: 'proton' | 'native'
  profileLoaded: boolean
}

const validSections = new Set<ModSection>(['local', 'remote', 'settings'])
const validFilters = new Set<LocalModFilter>(['all', 'enabled', 'disabled'])
const validLocalSorts = new Set<LocalModSort>(['name', 'status'])
const validRemoteSources = new Set<RemoteModSource>(['gamebanana', 'github'])
const validRemoteSorts = new Set<RemoteModSort>(['latest', 'downloads', 'likes'])
const modPrefsStorageKey = 'ssmt4.mod-preferences.v1'

/** 返回 Mod 管理页面偏好的默认值副本。 */
export function modPreferenceDefaults(): ModPreferences {
  return {
    defaultFilter: 'all',
    localSort: 'status',
    showModDetails: true,
    autoEnableOnImport: true,
    confirmBatchDisable: true,
    defaultRemoteSource: 'gamebanana',
    defaultRemoteSort: 'latest',
    autoEnableRemoteInstall: false,
    organizeByCategory: true,
  }
}

/** 按白名单校验外部 JSON 中的枚举字段，未知值一律回退到默认偏好。 */
function pickAllowed<T extends string>(value: unknown, allowed: ReadonlySet<T>, fallback: T): T {
  return typeof value === 'string' && allowed.has(value as T) ? (value as T) : fallback
}

/** 规范化任意输入为合法的 Mod 管理偏好对象，缺省或异常字段自动回退。 */
export function parseModPreferences(raw: unknown): ModPreferences {
  const defaults = modPreferenceDefaults()
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return defaults
  const input = raw as Record<string, unknown>
  return {
    defaultFilter: pickAllowed(input.defaultFilter, validFilters, defaults.defaultFilter),
    localSort: pickAllowed(input.localSort, validLocalSorts, defaults.localSort),
    showModDetails: typeof input.showModDetails === 'boolean' ? input.showModDetails : defaults.showModDetails,
    autoEnableOnImport: typeof input.autoEnableOnImport === 'boolean'
      ? input.autoEnableOnImport
      : defaults.autoEnableOnImport,
    confirmBatchDisable: typeof input.confirmBatchDisable === 'boolean'
      ? input.confirmBatchDisable
      : defaults.confirmBatchDisable,
    defaultRemoteSource: pickAllowed(input.defaultRemoteSource, validRemoteSources, defaults.defaultRemoteSource),
    defaultRemoteSort: pickAllowed(input.defaultRemoteSort, validRemoteSorts, defaults.defaultRemoteSort),
    autoEnableRemoteInstall: typeof input.autoEnableRemoteInstall === 'boolean'
      ? input.autoEnableRemoteInstall
      : defaults.autoEnableRemoteInstall,
    organizeByCategory: typeof input.organizeByCategory === 'boolean'
      ? input.organizeByCategory
      : defaults.organizeByCategory,
  }
}

/** 从浏览器本地存储读取 Mod 管理偏好，解析失败时安全回退默认值。 */
export function readModPreferences(storage?: Pick<Storage, 'getItem'>): ModPreferences {
  const store = storage ?? (typeof window !== 'undefined' ? window.localStorage : undefined)
  if (!store) return modPreferenceDefaults()
  try {
    const text = store.getItem(modPrefsStorageKey)
    if (!text) return modPreferenceDefaults()
    return parseModPreferences(JSON.parse(text))
  } catch {
    return modPreferenceDefaults()
  }
}

/** 把 Mod 管理偏好序列化写入浏览器本地存储。 */
export function writeModPreferences(prefs: ModPreferences, storage: Pick<Storage, 'setItem'>): ModPreferences
export function writeModPreferences(prefs: ModPreferences): ModPreferences | Promise<ModPreferences>
export function writeModPreferences(prefs: ModPreferences, storage?: Pick<Storage, 'setItem'>) {
  const normalized = parseModPreferences(prefs)
  const encoded = JSON.stringify(normalized)
  if (!storage && browserStorageBridge(true)) return writeModPreferenceStorage(modPrefsStorageKey, encoded, normalized)
  const store = storage ?? (typeof window !== 'undefined' ? window.localStorage : undefined)
  if (!store) return normalized
  try {
    store.setItem(modPrefsStorageKey, encoded)
  } catch (error) {
    if (storage) throw error
  }
  return normalized
}

/** 解析路由查询中的侧边栏分区，非法或缺失参数统一回退到本地 Mod 管理。 */
export function resolveModSection(value: unknown): ModSection {
  if (typeof value === 'string' && validSections.has(value as ModSection)) {
    return value as ModSection
  }
  return 'local'
}

/** 判断游戏配置是否处于可启用 3DMigoto 的状态（原生运行模式不加载 Mod）。 */
export function isGameMigotoEnabled(profile: GameProfile | null | undefined): boolean {
  if (!profile) return false
  return profile.launch.migotoEnabled && profile.runtime.mode !== 'native'
}

/** 根据活动数据目录和安装任务编号拼接游戏专属 Mod 子目录路径。 */
export function formatGameDataSubdir(
  dataDir: string,
  taskId: string | undefined,
  folder: 'Mod' | '.Mod' | 'ModDX12' | 'ShaderFixes',
): string {
  const base = dataDir.replace(/\/$/, '')
  if (!base || !taskId) return ''
  return `${base}/Game/${taskId}/${folder}`
}

/** 根据关键词、启停状态和排序方式筛选本地 Mod 列表。 */
export function filterLocalMods(
  mods: readonly LocalModEntry[],
  options: LocalModQuery,
): LocalModEntry[] {
  const term = options.query.trim().toLowerCase()
  const sort = options.sort ?? 'status'
  const filtered = mods.filter(entry => {
    if (options.filter === 'enabled' && !entry.enabled) return false
    if (options.filter === 'disabled' && entry.enabled) return false
    if (!term) return true
    const fields = [entry.name, entry.relativePath, entry.author ?? '', entry.category ?? '']
    return fields.some(field => field.toLowerCase().includes(term))
  })
  return [...filtered].sort((left, right) => {
    if (sort === 'status' && left.enabled !== right.enabled) return left.enabled ? -1 : 1
    return left.name.localeCompare(right.name)
  })
}

const knownCategories = new Set(['character', 'ui', 'shader'])

/** 解析已知 Mod 分类对应的语言键；未知分类直接回显原始标签。 */
export function resolveModCategoryLabel(category: string, t: (key: string) => string): string {
  return knownCategories.has(category) ? t(`mods.remote.categories.${category}`) : category
}

/** 规范化并校验远程 Mod 对应网站链接，仅允许安全的 HTTP(S) 地址。 */
export function modWebsiteUrl(entry: Pick<RemoteModEntry, 'websiteUrl'>): string | null {
  return webAddress(entry.websiteUrl)
}

/** 格式化下载数或点赞数，便于列表窄行紧凑展示。 */
export function formatCompactCount(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return '0'
  if (value >= 1000) return `${(value / 1000).toFixed(value >= 10000 ? 0 : 1)}k`
  return String(Math.round(value))
}

/** 仅用于界面路径提示；真正打开的目录由宿主重新扫描确定。 */
export function resolveModFolderPath(modsDirectory: string, relativePath?: string): string {
  const cleanRoot = modsDirectory.replace(/\/+$/, '')
  if (!cleanRoot) return ''
  const cleanRel = (relativePath ?? '').replace(/^\/+/, '')
  if (!cleanRel) return cleanRoot
  const gameRoot = cleanRoot.replace(/\/(?:Mod|Mods)$/i, '')
  return `${gameRoot}/${cleanRel}`
}

/** 在界面示例预览模式下不可变地切换条目的启停状态与 Mod/.Mod 目录前缀。 */
export function applyLocalModFolderState(
  mods: readonly LocalModEntry[],
  modIds: readonly string[],
  enabled: boolean,
): LocalModEntry[] {
  const targets = new Set(modIds)
  return mods.map(entry => {
    if (!targets.has(entry.id) || entry.actionable === false || entry.enabled === enabled) return entry
    const leaf = entry.relativePath.replace(/^(?:\.Mod|Mods|Mod)\//i, '')
    return {
      ...entry,
      enabled,
      relativePath: `${enabled ? 'Mod' : '.Mod'}/${leaf}`,
    }
  })
}

/** 按关键词、来源、分类与排序规则过滤远程 Mod 列表，避免直接修改原数组。 */
export function sortAndFilterRemoteMods(
  mods: readonly RemoteModEntry[],
  filters: RemoteModQuery,
): RemoteModEntry[] {
  const term = filters.query.trim().toLowerCase()
  const filtered = mods.filter(entry => {
    if (filters.source && filters.source !== 'all' && entry.source !== filters.source) return false
    if (filters.category !== 'all' && entry.category !== filters.category) return false
    if (!term) return true
    const fields = [entry.name, entry.summary, entry.author, entry.category]
    return fields.some(field => field.toLowerCase().includes(term))
  })
  return [...filtered].sort((left, right) => {
    if (filters.sort === 'downloads') return right.downloads - left.downloads
    if (filters.sort === 'likes') return right.likes - left.likes
    return right.updatedAt.localeCompare(left.updatedAt)
  })
}
