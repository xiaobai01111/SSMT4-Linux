import { browserBookmarkDatabase } from './browser-storage-bookmarks.mjs'
import { browserDraftRecords } from './browser-storage-drafts.mjs'
import { browserStorageProtocol } from './browser-storage-protocol.mjs'

const factories = { browserBookmarkDatabase, browserDraftRecords, browserStorageProtocol }

// 维护页不加载应用脚本；同一组工厂随只读页面注入，不把任意内容当代码执行。
export function browserStorageSource(webAddress, runtime) {
  const dependencies = Object.entries(factories).map(([name, factory]) => `${name}: (${factory.toString()})`)
  return `(${browserStorageTools.toString()})(${webAddress.toString()}, ${JSON.stringify(runtime)}, { ${dependencies.join(', ')} })`
}

// 渲染器链接真实模块，离线维护传入同一批工厂的源码。
export function browserStorageTools(webAddress, runtime, modules = factories) {
  const protocol = modules.browserStorageProtocol()
  const { object, invalid, same } = protocol
  const { draft, encodeDraft } = modules.browserDraftRecords(runtime, protocol)
  const { readBookmarks, ...bookmarks } = modules.browserBookmarkDatabase(webAddress, protocol)
  const draftPrefix = 'ssmt4.game-settings.v1:'
  const modKey = 'ssmt4.mod-preferences.v1'
  const matchDraft = /^(?:preview|game:[a-z0-9_-]{1,96})$/
  const modShape = {
    defaultFilter: ['all', 'enabled', 'disabled'], localSort: ['name', 'status'], showModDetails: true,
    autoEnableOnImport: true, confirmBatchDisable: true, defaultRemoteSource: ['gamebanana', 'github'],
    defaultRemoteSort: ['latest', 'downloads', 'likes'], autoEnableRemoteInstall: true, organizeByCategory: true,
  }

  function validPreference(value, example) {
    return Array.isArray(example) ? example.includes(value) : typeof value === 'boolean'
  }

  function preferences(text) {
    // 不经界面默认化：缺字段或字段类型错误均为不可读，不是可接受的当前值。
    const prefs = object(JSON.parse(text))
    if (Object.keys(prefs).length !== Object.keys(modShape).length) throw invalid()
    for (const [key, example] of Object.entries(modShape)) {
      if (!validPreference(prefs[key], example)) throw invalid()
    }
    return { formatVersion: 1, preferences: prefs }
  }

  // 只有白名单角色可以映射到现场的键；还原指令不能自己提供键名。
  function localKey(role) {
    if (role === 'mod-preferences') return modKey
    if (role.startsWith('draft:') && matchDraft.test(role.slice(6))) return draftPrefix + role.slice(6)
    throw invalid()
  }

  function localRole(key) {
    if (key === modKey) return 'mod-preferences'
    if (!key.startsWith(draftPrefix)) return
    const draftId = key.slice(draftPrefix.length)
    if (matchDraft.test(draftId)) return `draft:${draftId}`
  }

  // null 表示未设置，不是默认值，也不是解析失败后的返回值。
  function projectLocal(role, text) {
    if (text === null) return null
    return role === 'mod-preferences' ? preferences(text) : draft(text).value
  }

  function readLocal(role, local) { return projectLocal(role, local.getItem(localKey(role))) }

  function encodePreference(after) {
    if (after === null) return null
    const encoded = JSON.stringify(after.preferences)
    if (!same(preferences(encoded), after)) throw invalid()
    return encoded
  }

  function restoreLocal({ role, before, after, verifyOnly }, local) {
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

  function rolesIn(store) {
    // 查询已存在的白名单草稿，不遍历或读取其他来源下的业务数据和凭据。
    const roles = new Set(['mod-preferences'])
    for (let index = 0; index < store.length; index++) {
      const key = store.key(index)
      const role = key && localRole(key)
      if (role) roles.add(role)
    }
    return roles
  }

  async function collect(report, role, read) {
    try {
      const value = await read()
      if (value !== null) report.records[role] = value
    } catch (error) {
      // 单一项目不可读不阻断其他来源；错误只报告角色，不带原文。
      report.unreadable.push(role)
      if (error?.message === 'BROWSER_STORAGE_CREDENTIAL') report.credentials.push(role)
    }
  }

  async function snapshot({ idb, local }) {
    const report = { records: {}, unreadable: [], credentials: [] }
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
