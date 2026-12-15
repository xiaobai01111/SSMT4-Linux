import type { Bookmark } from '../../features/storage/bookmarks.ts'
import type { Restoration, StorageProtocol, StorageRecord, WebAddress } from './protocol.ts'

type Collection = { previous: number, urls: Set<string>, safe: Bookmark[], hidden: Bookmark[] }
export type BookmarkRecord = StorageRecord<{ links: Bookmark[] }>
type Access<T> = (store: IDBObjectStore, created: boolean) => Promise<T>
type Upgrade<T> = Promise<{ value: T } | { error: unknown }>

// 维护页与旧档案迁移都使用同一套书签结构校验和事务完成屏障。
export function browserBookmarkDatabase(webAddress: WebAddress, { object, invalid, sensitive, credentialUrl, same }: StorageProtocol) {
  const databaseName = 'ssmt4.bookmarks'

  function authenticatedLink(url: string) {
    const authenticated = credentialUrl(url)
    if (webAddress(url) !== url) throw authenticated ? sensitive() : invalid()
    return authenticated
  }

  function verifyLink(link: Record<string, unknown>, { previous, urls }: Collection, url: string): Bookmark {
    // 自增 ID 必须严格递增，唯一 URL 的约束对应原书签表索引。
    const { id, name } = link
    if (Object.keys(link).length !== 3 || typeof id !== 'number' || !Number.isSafeInteger(id) || id <= previous) throw invalid()
    if (typeof name !== 'string' || !name.trim() || urls.has(url)) throw invalid()
    return { id, name, url }
  }

  function collectLink(collection: Collection, row: unknown) {
    const fields = object(row)
    // 带认证信息的错误 URL 单独报告，不能误认为可归档的新增项。
    if (typeof fields.url !== 'string') throw invalid()
    const authenticated = authenticatedLink(fields.url)
    const link = verifyLink(fields, collection, fields.url)
    collection.previous = link.id
    collection.urls.add(link.url)
    const list = authenticated ? collection.hidden : collection.safe
    list.push(link)
  }

  function bookmarkFields(links: unknown) {
    if (!Array.isArray(links)) throw invalid()
    const entries: Collection = { previous: 0, urls: new Set(), safe: [], hidden: [] }
    for (const row of links) collectLink(entries, row)
    const value: BookmarkRecord = { formatVersion: 1, links: entries.safe }
    if (entries.hidden.length) value.needsConfiguration = ['urls']
    return { value, hidden: entries.hidden }
  }

  function bookmarks(links: unknown) { return bookmarkFields(links).value }

  function result<T>(request: IDBRequest<T>) {
    return new Promise<T>((resolve, reject) => {
      request.onsuccess = () => resolve(request.result)
      request.onerror = () => reject(request.error)
    })
  }

  function complete(transaction: IDBTransaction) {
    const { promise, resolve, reject } = Promise.withResolvers<void>()
    transaction.oncomplete = () => resolve()
    transaction.onabort = () => reject(transaction.error ?? invalid())
    return promise
  }

  function createLinks(database: IDBDatabase) {
    const store = database.createObjectStore('links', { keyPath: 'id', autoIncrement: true })
    store.createIndex('url', 'url', { unique: true })
    return store
  }

  function verifyIndex(store: IDBObjectStore) {
    const url = store.index('url')
    if (store.indexNames.length !== 1 || url.keyPath !== 'url' || !url.unique || url.multiEntry) throw invalid()
  }

  function checkedLinks(database: IDBDatabase, transaction: IDBTransaction) {
    // 读取 schema 不只检查版本号，防止外部同名库被误认为原书签数据。
    const store = transaction.objectStore('links')
    if (database.version !== 1 || database.objectStoreNames.length !== 1) throw invalid()
    if (store.keyPath !== 'id' || !store.autoIncrement) throw invalid()
    verifyIndex(store)
    return store
  }

  async function databaseExists(idb: IDBFactory) {
    if (typeof idb.databases !== 'function') throw invalid()
    const entry = (await idb.databases()).find(item => item.name === databaseName)
    if (!entry) return false
    if (entry.version !== 1) throw invalid()
    return true
  }

  function abortWrite(transaction: IDBTransaction, error: unknown): never {
    try { transaction.abort() } catch (abortError) {
      // 浏览器可能已因请求失败中止事务；此时继续抛原始错误。
      throw abortError && typeof abortError === 'object' && 'name' in abortError && abortError.name === 'InvalidStateError'
        ? error : new AggregateError([error, abortError], 'BROWSER_STORAGE_ABORT_FAILED')
    }
    throw error
  }

  function runTransaction<T>(transaction: IDBTransaction, operation: () => Promise<T>) {
    return Promise.resolve().then(operation).catch(error => abortWrite(transaction, error))
  }

  async function upgradeValue<T>(upgrade: Upgrade<T>) {
    const outcome = await upgrade
    if ('error' in outcome) throw outcome.error
    return outcome.value
  }

  async function openBookmarkDatabase<T>(idb: IDBFactory, { allowCreation, run }: { allowCreation: boolean, run: Access<T> }) {
    const request = idb.open(databaseName, 1)
    let upgrade: Upgrade<T> | undefined
    request.onupgradeneeded = () => {
      const transaction = request.transaction
      // 只有版本变更事件应当持有升级事务，缺少它时不继续建表。
      if (!transaction) throw invalid()
      if (!allowCreation) return transaction.abort()
      // 首次保存的建表和写入在同一个版本事务。打开请求成功前也可能已有业务错误。
      upgrade = runTransaction(transaction, () => run(createLinks(request.result), true)).then(
        value => ({ value }), error => ({ error }),
      )
    }
    const database = await result(request).catch(async error => {
      // 可能先收到 AbortError；应将首次写入的具体错误交给提交者。
      if (upgrade) await upgradeValue(upgrade)
      throw error
    })
    return { database, upgrade }
  }

  async function idbAccess<T>(idb: IDBFactory, mode: 'readonly' | 'readwrite', run: Access<T>): Promise<T | null> {
    const exists = await databaseExists(idb)
    // 严格读取不能因库不存在而创建空库，也不能接管模式已变化的库。
    if (!exists && mode === 'readonly') return null
    const { database, upgrade } = await openBookmarkDatabase(idb, { allowCreation: mode === 'readwrite' && !exists, run })
    try {
      // 初始化不另开事务，否则失败时可能在本来未建库的档案中留下空库。
      if (upgrade) return await upgradeValue(upgrade)
      const transaction = database.transaction('links', mode)
      // 保存方要等 oncomplete；请求返回成功仍可能在写盘时撤销整个事务。
      const done = complete(transaction)
      const operation = runTransaction(transaction, () => run(checkedLinks(database, transaction), false))
      const [reply] = await Promise.all([operation, done])
      return reply
    } finally { database.close() }
  }

  async function readFields(store: IDBObjectStore) { return bookmarkFields(await result(store.getAll())) }

  function readBookmarks(idb: IDBFactory) {
    return idbAccess(idb, 'readonly', async store => (await readFields(store)).value)
  }

  function replacement(target: BookmarkRecord, before: unknown, current: ReturnType<typeof bookmarkFields> | null) {
    if (!same(current?.value ?? null, before)) throw invalid()
    // 用收据中的原始 ID 排序；与现场秘密冲突时整批撤销而不是改写 ID。
    const rows = [...target.links, ...(current?.hidden ?? [])].sort((a, b) => a.id - b.id)
    if (!same(bookmarks(rows), target)) throw sensitive()
    return rows
  }

  async function removeBookmarks(idb: IDBFactory, { before, verifyOnly }: Omit<Restoration<BookmarkRecord>, 'after'>) {
    const current = await readBookmarks(idb)
    if (current?.needsConfiguration || !same(current, before)) throw invalid()
    // 不存在与空库并不等价；只能在离线档案的独占维护阶段删除数据库。
    if (current && !verifyOnly) await result(idb.deleteDatabase(databaseName))
  }

  async function restoreBookmarks(idb: IDBFactory, { before, after, verifyOnly }: Restoration<BookmarkRecord>) {
    if (after === null) return removeBookmarks(idb, { before, verifyOnly })
    const target = bookmarks(after.links)
    if (!same(target, after) || target.needsConfiguration) throw invalid()
    // 预检与发布复用同一前值比较和合并逻辑；区别只是事务读写模式。
    if (verifyOnly) {
      replacement(target, before, await idbAccess(idb, 'readonly', readFields))
      return
    }
    await idbAccess(idb, 'readwrite', async (store, created) => {
      const rows = replacement(target, before, created ? null : await readFields(store))
      // 清空、逐条恢复和读回核对属于同一个事务；不得留下部分书签。
      await result(store.clear())
      for (const row of rows) await result(store.add(row))
      if (!same((await readFields(store)).value, target)) throw invalid()
    })
  }

  // 读写调用者只能取得已核验投影或已完成事务的业务返回值。
  return { bookmarks, createLinks, idbAccess, readBookmarks, restoreBookmarks, result }
}
