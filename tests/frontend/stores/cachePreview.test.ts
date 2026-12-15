import assert from 'node:assert/strict'
import test from 'node:test'
import type { CacheBridge, CacheCleanupPreview, CacheState } from '../../../src/features/storage/cache.ts'
import { reply, windowStore, type CacheResult, type CacheRow, type CacheStub } from './cacheStore.ts'

// 按宿主方法记录实参，避免把勾选编号数组误当成确认标记。
type Request<K extends keyof CacheBridge> = Parameters<CacheBridge[K]>

// 让扫描、预览和执行各有独立编号，便于发现对上一阶段号的误用。
const scanId = '1-2-1', refreshed = '1-2-2', cleanupId = '1-2-3'
const initialId = '1-3-1', firstBatch = '1-3-2', lastBatch = '1-3-3'
const candidate = (id: number, state: CacheState = 'Safe'): CacheRow => ({ id: String(id), count: 1, selectable: true, state })
// 宿主回执提供范围统计；页面不应从当前可见行自行拼出新预览。
const preview = (previewId: string, items: number, retainedItems = 0): CacheCleanupPreview => ({ previewId, items, retainedItems,
  projects: items ? 1 : 0, files: items, estimated: '0', retained: '0' })

function bridge(overrides: CacheStub): CacheStub {
  // 默认只留一个保留期内对象，使全部清理与安全清理的资格不同。
  return { scan: () => reply({ operationId: scanId }), summary: () => reply({ safeItems: 0, retainedItems: 1 }),
    status: operationId => reply({ operationId, phase: 'complete', issues: [], issueCount: 0, processed: 0 }),
    page: () => reply({ items: [candidate(0, 'Retained')], next: null }), ...overrides }
}

function markRange(store: ReturnType<typeof windowStore>['store'], offset: number, count: number) {
  // 通过页面的公开勾选动作选择每一条，而不直接修改 Set。
  for (let index = offset; index < offset + count; index++) assert.equal(store.toggle(String(index), true), true)
}

test('将三页勾选分批送入最新预览，只确认最后一个编号并自动重扫', async t => {
  const requests: Request<'preview' | 'previewAdd' | 'cleanConfirm'>[] = []
  let scanned = 0
  const { store } = windowStore(t, bridge({
    scan() { scanned++; return reply({ operationId: scanId }) },
    page(id, offset) {
      if (id === refreshed) return reply({ items: [], next: null })
      const items = Array.from({ length: offset === 100 ? 1 : 50 }, (_, i) => candidate(offset + i))
      // 即使有坏数据把非可释放状态误标为可选，页面也不能将它记入清理选择。
      if (offset === 100) items.push(candidate(101, 'Unknown'), candidate(102, 'InUse'), candidate(103, 'RecoveryRequired'))
      return reply({ items, next: offset < 100 ? offset + 50 : null })
    },
    preview(id, mode) { requests.push([id, mode]); return reply(preview(initialId, 0)) },
    previewAdd(id, ids) {
      // 新批次换号后，下一批必须使用刚获得的预览编号。
      requests.push([id, ids])
      return reply(id === initialId ? preview(firstBatch, ids.length) : preview(lastBatch, 101))
    },
    cleanConfirm(id, confirmed) { requests.push([id, confirmed]); return reply({ operationId: cleanupId }) },
    cleanStatus: operationId => reply({ operationId, phase: 'complete', failed: 0, issues: [], rescanId: refreshed }),
  }))
  await store.scan()
  markRange(store, 0, 50)
  await store.readPage(50)
  markRange(store, 50, 50)
  await store.readPage(100)
  markRange(store, 100, 1)
  for (const id of ['101', '102', '103']) assert.equal(store.toggle(id, true), false)
  await store.prepareCleanup('selected')
  assert.equal(store.preview?.previewId, lastBatch)
  assert.equal(store.preview?.items, 101)
  assert.equal(store.selected.size, 101)
  // 96 条是 IPC 和原生都能接收的上限，不应把未加载的受保护项注入下一批。
  const ids = Array.from({ length: 101 }, (_, id) => String(id))
  assert.deepEqual(requests, [[scanId, 'selected'], [initialId, ids.slice(0, 96)], [firstBatch, ids.slice(96)]])
  await store.confirmCleanup()
  assert.deepEqual(requests.at(-1), [lastBatch, true])
  // 重扫由真实执行回执提供编号，页面的主动启动扫描只发生在一开始。
  assert.equal(scanned, 1)
  assert.equal(store.scanId, refreshed)
  assert.equal(store.selected.size, 0)
  assert.equal(store.preview, undefined)
})

test('合并行只预览逐个勾选的原始编号，翻成员页或收起不会扩大选择', async t => {
  const sent: string[] = []
  const { store } = windowStore(t, bridge({
    page: () => reply({ items: [{ ...candidate(4), count: 51 }], next: null }),
    members: (_, { id, offset }) => {
      assert.equal(id, '4')
      // 插入其他分组的编号间隔，确保窗口不会用连续区间代替成员 ID。
      const ids = offset ? [104] : Array.from({ length: 50 }, (_, i) => 4 + 2 * i)
      return reply({ items: ids.map(i => ({ id: String(i), allocated: '4096' })), next: offset ? null : 50 })
    },
    preview: () => reply(preview(initialId, 0)),
    previewAdd: (_, ids) => { sent.push(...ids); return reply(preview(firstBatch, ids.length)) },
  }))
  await store.scan()
  assert.equal(store.toggle('4', true), false)
  await store.readPage(0, '4')
  assert.ok(store.toggle('6', true))
  assert.equal(store.toggle('104', true), false)
  await store.readPage(50, '4')
  assert.ok(store.toggle('104', true))
  // 收起只改变可见成员，不是取消选择，也不能将代表编号补入预览。
  store.memberPage = undefined
  assert.equal(store.toggle('4', true), false)
  await store.prepareCleanup('selected')
  assert.deepEqual(sent, ['6', '104'])
})

test('零字节保留项可预览，取消只作废本地确认并保留当前勾选', async t => {
  const requests: Request<'preview' | 'cleanConfirm'>[] = []
  const { store } = windowStore(t, bridge({
    preview(id, mode) { requests.push([id, mode]); return reply(preview(initialId, 1, 1)) },
    cleanConfirm(...args) { requests.push(args); return reply({ operationId: cleanupId }) },
  }))
  await store.scan()
  assert.equal(store.canCleanSafe, false)
  assert.ok(store.canPreviewAll)
  assert.ok(store.toggle('0', true))
  await store.prepareCleanup('allUnused')
  // 全部范围由宿主给出，零字节保留项仍必须经过明确确认。
  assert.equal(store.preview?.retainedItems, 1)
  assert.equal(store.preview?.retained, '0')
  // 关闭确认框不会发送任何确认请求，原勾选可继续编辑。
  store.dismissPreview()
  await store.confirmCleanup()
  assert.equal(store.preview, undefined)
  assert.deepEqual([...store.selected], ['0'])
  assert.deepEqual(requests, [[scanId, 'allUnused']])
})

test('切换分类清空旧勾选和预览，清理后重扫仍使用所选分类', async t => {
  const requests: Request<'preview' | 'cleanSafe'>[] = []
  const { store } = windowStore(t, bridge({
    summary: (_, source) => reply({ safeItems: Number(source === 'logs'), retainedItems: Number(!source) }),
    page(id, _offset, source) {
      if (id === refreshed) assert.equal(source, 'logs')
      return reply({ items: id === refreshed ? [] : [candidate(source === 'logs' ? 4 : 0)], next: null })
    },
    preview(...args) { requests.push(args); return reply(preview(initialId, 1)) },
    cleanSafe(...args) { requests.push(args); return reply({ operationId: cleanupId }) },
    cleanStatus: operationId => reply({ operationId, phase: 'complete', failed: 0, issues: [], rescanId: refreshed }),
  }))
  await store.scan()
  assert.ok(store.toggle('0', true))
  await store.prepareCleanup('allUnused')
  // 分类切换必须使已取得的默认预览失效，否则确认可能误删另一类。
  await store.setSource('logs')
  assert.equal(store.preview, undefined)
  assert.equal(store.canPreviewSelected, false)
  assert.equal(store.toggle('0', true), false)
  assert.ok(store.toggle('4', true))
  await store.prepareCleanup('allUnused')
  store.dismissPreview()
  // 执行后跟随宿主重扫仍要保持同一范围，不能退回默认缓存。
  await store.cleanSafe()
  assert.equal(store.source, 'logs')
  assert.equal(store.scanId, refreshed)
  assert.deepEqual(requests, [[scanId, 'allUnused'], [scanId, 'allUnused', 'logs'], [scanId, 'logs']])
})

test('取消等待中的预览会阻止后续分批和任何确认', async t => {
  const waiting = Promise.withResolvers<CacheResult<'preview'>>()
  const writes: Request<'previewAdd' | 'cleanConfirm'>[] = []
  const { store } = windowStore(t, bridge({
    preview: () => waiting.promise,
    previewAdd(...args) { writes.push(args); return reply(preview(lastBatch, 1)) },
    cleanConfirm(...args) { writes.push(args); return reply({ operationId: cleanupId }) },
  }))
  await store.scan()
  assert.ok(store.toggle('0', true))
  const request = store.prepareCleanup('selected')
  assert.equal(store.busy, true)
  store.dismissPreview()
  // 假装取消后第一份空预览才抵达；它既不能更新页面，也不能启动第二次请求。
  waiting.resolve(reply(preview(initialId, 0)))
  await request
  await store.confirmCleanup()
  assert.equal(store.preview, undefined)
  assert.equal(store.busy, false)
  assert.deepEqual(writes, [])
})

test('新快照清空旧确认和勾选，分批预览失效时不使用已过期的编号', async t => {
  let liveScan = scanId
  const confirmations: Request<'cleanConfirm'>[] = []
  const { store } = windowStore(t, bridge({
    scan: () => reply({ operationId: liveScan }),
    preview: () => reply(preview(initialId, 1)),
    previewAdd: () => ({ error: 'stale preview', errorCode: 'CACHE_PREVIEW_EXPIRED' }),
    cleanConfirm(...args) { confirmations.push(args); return reply({ operationId: cleanupId }) },
  }))
  await store.scan()
  assert.ok(store.toggle('0', true))
  await store.prepareCleanup('allUnused')
  assert.equal(store.preview?.previewId, initialId)
  liveScan = refreshed
  // 快照更换之后相同数值的条目号无法代替前一轮的身份和预览。
  await store.scan()
  assert.equal(store.scanId, refreshed)
  assert.equal(store.preview, undefined)
  assert.equal(store.selected.size, 0)
  await store.confirmCleanup()
  assert.ok(store.toggle('0', true))
  // 空预览成功但追加报过期时，不能退回空预览作为确认依据。
  await store.prepareCleanup('selected')
  assert.equal(store.preview, undefined)
  assert.match(store.previewFailure, /^清理预览已失效/)
  await store.confirmCleanup()
  assert.deepEqual(confirmations, [])
})

test('确认回执丢失后废弃旧预览并要求新扫描，不重发为另一场清理', async t => {
  const confirmations: Request<'cleanConfirm'>[] = []
  const { store, notices } = windowStore(t, bridge({
    preview: () => reply(preview(initialId, 1, 1)),
    cleanConfirm(...args) { confirmations.push(args); return { error: '确认回执中断' } },
  }))
  await store.scan()
  await store.prepareCleanup('allUnused')
  await store.confirmCleanup()
  // 执行是否成功尚不确定，失去回执不能使旧的授权重新可用。
  assert.equal(store.preview, undefined)
  assert.equal(store.scanId, null)
  assert.equal(store.canPreviewAll, false)
  assert.equal(store.cleanupFailure, '')
  assert.equal(notices.length, 2)
  assert.match(notices[1]![2], /^无法确认清理结果/)
  // 既无旧预览号也无执行号时，确认和续读入口均不能发出请求。
  await store.confirmCleanup()
  await store.retryCleanup()
  assert.deepEqual(confirmations, [[initialId, true]])
})
