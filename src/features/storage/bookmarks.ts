import { browserRecords, browserStorageBridge, desktopData } from './browser.ts'
import { webAddress } from '../../shared/webAddress.ts'

export interface WebLink { name: string, url: string }
export interface Bookmark extends WebLink { id: number }
export type BookmarkChange = { previous?: Bookmark, next: WebLink } | { previous: Bookmark, next?: never }
type BookmarkErrorKey = 'websites.validation.changed' | 'websites.validation.name' | 'websites.validation.url' | 'websites.validation.duplicate'
// 表单校验和跨窗口更新冲突由页面处理，不是收藏数据库故障。
export class BookmarkRejection extends Error {
  readonly field?: 'name' | 'url'

  constructor(key: BookmarkErrorKey, field?: 'name' | 'url') {
    super(key)
    this.field = field
  }
}

function resultOf<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error)
  })
}

function openBookmarks() {
  // 个人收藏存入当前 Chromium 配置；内置导航随应用分发，无需初始化到用户数据库。
  const request = indexedDB.open('ssmt4.bookmarks', 1)
  request.onupgradeneeded = () => {
    // 自增键保留添加顺序。唯一索引在多个窗口同时收藏同一地址时也能阻止重复。
    browserRecords.createLinks(request.result)
  }
  return resultOf(request)
}

async function applyChange(store: IDBObjectStore, { previous, next }: BookmarkChange) {
  if (previous) {
    // 在写事务里核对打开表单时的快照，旧表单不能覆盖另一窗口刚完成的编辑或删除。
    const saved: Bookmark | undefined = await resultOf(store.get(previous.id))
    if (!saved || saved.name !== previous.name || saved.url !== previous.url) {
      throw new BookmarkRejection('websites.validation.changed')
    }
  }
  if (!next) return resultOf(store.delete(previous.id))
  const name = next.name.trim()
  const url = webAddress(next.url.trim())
  if (!name) throw new BookmarkRejection('websites.validation.name', 'name')
  if (!url) throw new BookmarkRejection('websites.validation.url', 'url')
  return previous ? resultOf(store.put({ id: previous.id, name, url })) : resultOf(store.add({ name, url }))
}

async function snapshot(store: IDBObjectStore, change?: BookmarkChange): Promise<Bookmark[]> {
  if (change) await applyChange(store, change)
  const links: Bookmark[] = await resultOf(store.getAll())
  // 只有符合当前网页地址约定的记录才会成为浏览器预览中的可点击链接。
  return links.filter(link => typeof link.name === 'string' && typeof link.url === 'string' && webAddress(link.url) === link.url)
}

function rejected(reason: string) {
  switch (reason) {
    case 'changed': return new BookmarkRejection('websites.validation.changed')
    case 'name': return new BookmarkRejection('websites.validation.name', 'name')
    case 'url': return new BookmarkRejection('websites.validation.url', 'url')
    case 'duplicate': return new BookmarkRejection('websites.validation.duplicate', 'url')
    default: return new Error('BROWSER_STORAGE_INVALID')
  }
}

export async function accessBookmarks(change?: BookmarkChange): Promise<Bookmark[]> {
  const bridge = browserStorageBridge('data')
  if (bridge) return desktopData(bridge, {
    role: 'bookmarks', edit: change, rejection: rejected,
    decode: value => {
      if (!Array.isArray(value)) throw new Error('BROWSER_STORAGE_INVALID')
      return browserRecords.bookmarks(value).links
    }
  })
  // 只有独立网页预览使用自己的 IndexedDB；桌面增删改由 Rust 处理。
  const database = await openBookmarks()
  try {
    const transaction = database.transaction('links', change ? 'readwrite' : 'readonly')
    const committed = new Promise<void>((resolve, reject) => {
      transaction.oncomplete = () => resolve()
      transaction.onabort = () => reject(transaction.error)
    })
    // 请求成功后磁盘提交仍可能失败。页面只展示已完成事务的快照。
    const [links] = await Promise.all([snapshot(transaction.objectStore('links'), change), committed])
    return links
  } finally {
    // 每次访问结束即释放连接，以便其他窗口或未来版本升级书签表。
    database.close()
  }
}
