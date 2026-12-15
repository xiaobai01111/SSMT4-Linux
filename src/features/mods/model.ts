import { modWorkspaces as bundled, modPreferences as bundledPreferences } from '../../shared/runtimeDeclarations.ts'
import type { GameResource, IpcFailure } from '../../desktop/bridge'
import type { GameProfile } from '../games/profile'
import type { MigotoSnapshot } from './migoto'
import { hasMessage } from '../../shared/translate.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'

// 目录提示、示例和工作区统计共用宿主启动时固定的声明。
export const workspaceLayouts = runtimeResource('modWorkspaces', bundled)

// 已删除的工作区不能指向默认任务，也不能通过原型属性构造路径。
export function workspaceLayout(id: string) {
  return Object.hasOwn(workspaceLayouts, id) ? workspaceLayouts[id] : undefined
}

/** Mod 管理页面的侧边栏分区标识。 */
export type ModSection = 'local' | 'remote' | 'settings'

/** 本地 Mod 列表状态筛选条件。 */
export type LocalModFilter = 'all' | 'enabled' | 'disabled'

/** 本地 Mod 列表排序方式。 */
export type LocalModSort = 'name' | 'status'

/** 已保存的来源标识由运行声明提供。 */
export type RemoteModSource = string

/** 远程 Mod 列表排序方式。 */
export type RemoteModSort = 'latest' | 'downloads' | 'likes'

export type RemoteModProvider = string

export interface RemoteModSite {
  id: RemoteModProvider
  name: string
  account: { configured: boolean | null, url: string } | null
  grantScheme: string | null
}

export interface RemoteModSites {
  available: boolean
  providers: RemoteModSite[]
  websites: Record<string, string>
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
  credential(game: string, provider: RemoteModProvider, token: string | null): Promise<boolean | IpcFailure>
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

/** 单款游戏在 Mod 管理页的汇总视图模型。 */
export interface GameModSummary {
  game: GameResource
  displayName: string
  importer?: MigotoSnapshot['importers'][number]
  migotoEnabled: boolean
}

const validSections = new Set<ModSection>(['local', 'remote', 'settings'])
const preferencePolicy = runtimeResource('modPreferences', bundledPreferences)
export const modPreferenceOptions = preferencePolicy.options

/** 返回 Mod 管理页面偏好的默认值副本。 */
export function modPreferenceDefaults(): ModPreferences {
  return { ...preferencePolicy.defaults } as unknown as ModPreferences
}

/** 浏览器预览允许缺省字段，保留配置中已登记的用户值。 */
export function parseModPreferences(raw: unknown): ModPreferences {
  const defaults = modPreferenceDefaults()
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return defaults
  const entries = Object.entries(preferencePolicy.defaults).map(([key, fallback]) => {
    const value = Object.hasOwn(raw, key) ? (raw as Record<string, unknown>)[key] : undefined
    const options = modPreferenceOptions[key]
    const valid = typeof fallback === 'boolean' ? typeof value === 'boolean'
      : typeof value === 'string' && options?.includes(value)
    return [key, valid ? value : fallback]
  })
  return Object.fromEntries(entries) as ModPreferences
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
  folder: string,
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
  const sort = options.sort ?? modPreferenceDefaults().localSort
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

/** 按界面已有的翻译键展示分类，未翻译的分类保留资源原名。 */
export function resolveModCategoryLabel(category: string, t: (key: string) => string): string {
  const key = `mods.remote.categories.${category}`
  return hasMessage(key) ? t(key) : category
}

/** 仅用于界面路径提示；真正打开的目录由宿主重新扫描确定。 */
export function resolveModFolderPath(modsDirectory: string, relativePath?: string): string {
  const cleanRoot = modsDirectory.replace(/\/+$/, '')
  if (!cleanRoot) return ''
  const cleanRel = (relativePath ?? '').replace(/^\/+/, '')
  if (!cleanRel) return cleanRoot
  const layout = Object.values(workspaceLayouts).find(item => cleanRoot.endsWith('/' + item.mods))
  if (!layout || !cleanRel.startsWith(layout.mods + '/')) return cleanRoot
  return cleanRoot.slice(0, -layout.mods.length) + cleanRel
}

/** 在界面示例预览模式下不可变地切换条目的启停状态与禁用包后缀。 */
export function applyLocalModFolderState(
  mods: readonly LocalModEntry[],
  modIds: readonly string[],
  enabled: boolean,
): LocalModEntry[] {
  const targets = new Set(modIds)
  return mods.map(entry => {
    if (!targets.has(entry.id) || entry.actionable === false || entry.enabled === enabled) return entry
    const parts = entry.relativePath.split('/')
    const leaf = parts.pop()?.replace(/\.disable$/, '')
    const directory = parts.join('/')
    const layout = Object.values(workspaceLayouts).find(item => item.mods === directory || item.disabled === directory)
    if (!layout || !leaf) return entry
    return {
      ...entry,
      enabled,
      relativePath: enabled ? `${layout.mods}/${leaf}` : `${layout.disabled}/${leaf}.disable`,
    }
  })
}
