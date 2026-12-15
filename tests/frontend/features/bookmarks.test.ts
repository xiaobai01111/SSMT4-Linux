import assert from 'node:assert/strict'
import { beforeEach, afterEach, test } from 'node:test'
import { IDBFactory } from 'fake-indexeddb'
import { accessBookmarks, BookmarkRejection, type WebLink } from '../../../src/features/storage/bookmarks.ts'

// 每个用例使用独立的数据库实例，保留真实请求、事务和唯一索引语义。
beforeEach(() => { globalThis.indexedDB = new IDBFactory() })
afterEach(() => { Reflect.deleteProperty(globalThis, 'indexedDB') })

const first: WebLink = { name: '运行时', url: 'https://runtime.example/' }
const second: WebLink = { name: '兼容性', url: 'https://compat.example/' }

test('收藏按添加顺序读取，更新保持编号，过期编辑不能覆盖另一窗口的保存', async () => {
  const [original] = await accessBookmarks({ next: { name: ` ${first.name} `, url: first.url.slice(0, -1) } })
  const [, later] = await accessBookmarks({ next: second })
  assert.ok(original && later)
  assert.deepEqual(original, { id: original.id, ...first })
  // 跨窗口旧表单在新事务中核对快照，不能被新字段相同的 UI 误认为有效。
  const current = { ...original, name: '当前运行时' }
  assert.deepEqual(await accessBookmarks({ previous: original, next: current }), [current, later])
  await assert.rejects(accessBookmarks({ previous: original }), { message: 'websites.validation.changed' })
  assert.deepEqual(await accessBookmarks({ previous: current }), [later])
  assert.deepEqual(await accessBookmarks(), [later])
})

test('并发收藏等价地址只提交一条，失败事务不损坏原列表', async () => {
  const [original] = await accessBookmarks({ next: first })
  assert.ok(original)
  // 两种拼写会产生同一个规范 URL，但在各自写事务开始前内容都有效。
  const replies = await Promise.allSettled([
    accessBookmarks({ next: second }),
    accessBookmarks({ next: { name: '同一站点', url: 'HTTPS://COMPAT.EXAMPLE' } }),
  ])
  const accepted = replies.filter(reply => reply.status === 'fulfilled')
  const rejected = replies.filter(reply => reply.status === 'rejected')
  assert.equal(accepted.length, 1)
  assert.equal(rejected.length, 1)
  assert.equal(rejected[0]!.reason.name, 'ConstraintError')
  // 用成功事务自己的回执比对最终存储，两个并发请求都可能先拿到写锁。
  const saved = accepted[0]!.value
  assert.deepEqual(await accessBookmarks(), saved)
  assert.deepEqual(saved.map(row => row.url), [original.url, second.url])
})

test('空名称和非法协议不可写入或覆盖现有收藏', async () => {
  const [original] = await accessBookmarks({ next: first })
  assert.ok(original)
  // 通过事务重读而不是只断言拒绝，避免覆盖旧行后才报告错误。
  await assert.rejects(accessBookmarks({ previous: original, next: { ...first, name: ' ' } }),
    { name: 'Error', message: 'websites.validation.name', field: 'name' })
  await assert.rejects(accessBookmarks({ next: { ...first, url: 'file:///tmp/report.html' } }), BookmarkRejection)
  assert.deepEqual(await accessBookmarks(), [original])
})
