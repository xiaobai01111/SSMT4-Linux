import { loaders as bundled, modPreferences as bundledPreferences } from '../runtimeDeclarations.ts'
import { browserBookmarkDatabase, type BookmarkRecord } from './bookmarks.ts'
import { browserDraftRecords, type DraftRecord } from './drafts.ts'
import { browserStorageProtocol, type Restoration, type StorageRecord, type WebAddress } from './protocol.ts'
import { runtimeResource } from '../runtimeResource.ts'
import type { GameRuntime } from '../../features/games/runtime.ts'
import type { ModPreferences } from '../../features/mods/model.ts'

type PreferenceRecord = StorageRecord<{ preferences: ModPreferences }>
type LocalRestore = ({ role: 'mod-preferences' } & Restoration<PreferenceRecord>)
  | ({ role: `draft:${string}` } & Restoration<DraftRecord>)
type Projected = BookmarkRecord | DraftRecord | PreferenceRecord
type Report = { records: Record<string, Projected>, unreadable: string[], credentials: string[] }

const migotoModes = runtimeResource('loaders', bundled)
const preferencePolicy = runtimeResource('modPreferences', bundledPreferences)
const factories = { browserBookmarkDatabase, browserDraftRecords, browserStorageProtocol }

// 维护页不加载应用脚本；同一组工厂随只读页面注入，不把任意内容当代码执行。
export function browserStorageSource(webAddress: WebAddress, runtime: GameRuntime) {
  const dependencies = Object.entries(factories).map(([name, factory]) => `${name}: (${factory.toString()})`)
  // 离线隔离页不能访问模块闭包，协议键与默认值一起按纯数据传入。
  const modules = `{ ${dependencies.join(', ')}, modes: ${JSON.stringify(migotoModes)}, preferencePolicy: ${JSON.stringify(preferencePolicy)} }`
  return `(${browserStorageTools.toString()})(${webAddress.toString()}, ${JSON.stringify(runtime)}, ${modules})`
}

// 渲染器链接真实模块，离线维护传入同一批工厂的源码。
export function browserStorageTools(webAddress: WebAddress, runtime: GameRuntime, modules = { ...factories, modes: migotoModes, preferencePolicy }) {
  const protocol = modules.browserStorageProtocol()
  const { object, invalid, same } = protocol
  const { draft, encodeDraft } = modules.browserDraftRecords(runtime, protocol, modules.modes)
  const { readBookmarks, ...bookmarks } = modules.browserBookmarkDatabase(webAddress, protocol)
  const draftPrefix = 'ssmt4.game-settings.v1:'
  const modKey = 'ssmt4.mod-preferences.v1'
  const matchDraft = /^(?:preview|game:[a-z0-9_-]{1,96})$/
  const { defaults, options } = modules.preferencePolicy

  function checkPreferences(prefs: Record<string, unknown>): asserts prefs is Record<string, unknown> & ModPreferences {
    // 恢复仅接受完整的原记录。默认值只用于确定字段类型。
    if (Object.keys(prefs).length !== Object.keys(defaults).length) throw invalid()
    for (const [key, example] of Object.entries(defaults)) {
      const value = Object.hasOwn(prefs, key) ? prefs[key] : undefined
      const allowed = typeof example === 'boolean' ? typeof value === 'boolean'
        : typeof value === 'string' && options[key]?.includes(value)
      if (!allowed) throw invalid()
    }
  }

  function preferences(text: string): PreferenceRecord {
    const prefs = object(JSON.parse(text))
    checkPreferences(prefs)
    return { formatVersion: 1, preferences: prefs }
  }

  // 只有白名单角色可以映射到现场的键；还原指令不能自己提供键名。
  function localKey(role: string) {
    if (role === 'mod-preferences') return modKey
    if (role.startsWith('draft:') && matchDraft.test(role.slice(6))) return draftPrefix + role.slice(6)
    throw invalid()
  }

  function localRole(key: string) {
    if (key === modKey) return 'mod-preferences'
    if (!key.startsWith(draftPrefix)) return
    const draftId = key.slice(draftPrefix.length)
    if (matchDraft.test(draftId)) return `draft:${draftId}`
  }

  // null 表示未设置，不是默认值，也不是解析失败后的返回值。
  function projectLocal(role: string, text: string | null) {
    if (text === null) return null
    return role === 'mod-preferences' ? preferences(text) : draft(text).value
  }

  function readLocal(role: string, local: Storage) { return projectLocal(role, local.getItem(localKey(role))) }

  function encodePreference(after: PreferenceRecord | null) {
    if (after === null) return null
    const encoded = JSON.stringify(after.preferences)
    if (!same(preferences(encoded), after)) throw invalid()
    return encoded
  }

  function restoreLocal({ role, before, after, verifyOnly }: LocalRestore, local: Storage) {
    const key = localKey(role)
    const raw = local.getItem(key)
    // 同一 JS 执行段内完成前值检查和替换，不在两者之间让出事件循环。
    if (!same(projectLocal(role, raw), before)) throw invalid()
    const encoded = role === 'mod-preferences' ? encodePreference(after) : encodeDraft(after, raw)
    // 预检使用相同的目标编码，但不触碰当前键；发布只需一次同步操作。
    if (verifyOnly) return
    if (encoded === null) local.removeItem(key)
    else local.setItem(key, encoded)
  }

  function rolesIn(store: Storage) {
    // 查询已存在的白名单草稿，不遍历或读取其他来源下的业务数据和凭据。
    const roles = new Set(['mod-preferences'])
    for (let index = 0; index < store.length; index++) {
      const key = store.key(index)
      const role = key && localRole(key)
      if (role) roles.add(role)
    }
    return roles
  }

  async function collect(report: Report, role: string, read: () => Projected | null | Promise<Projected | null>) {
    try {
      const value = await read()
      if (value !== null) report.records[role] = value
    } catch (error) {
      // 单一项目不可读不阻断其他来源；错误只报告角色，不带原文。
      report.unreadable.push(role)
      if (error instanceof Error && error.message === 'BROWSER_STORAGE_CREDENTIAL') report.credentials.push(role)
    }
  }

  async function snapshot({ idb, local }: { idb: IDBFactory, local: () => Storage }) {
    const report: Report = { records: {}, unreadable: [], credentials: [] }
    const reading = collect(report, 'bookmarks', () => readBookmarks(idb))
    try {
      const store = local()
      for (const role of rolesIn(store)) await collect(report, role, () => readLocal(role, store))
    } catch {
      // 档案存储被拒时无法列出具体草稿，通配角色覆盖所有未能核对的键。
      report.unreadable.push('mod-preferences', 'draft:*')
    }
    await reading
    return report
  }

  return { ...bookmarks, draft, localRole, projectLocal, readLocal, restoreLocal, same, snapshot }
}
