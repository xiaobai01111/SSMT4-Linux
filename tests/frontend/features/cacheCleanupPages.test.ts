import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'
import { setImmediate as turn } from 'node:timers/promises'
import { effectScope, ref, type Ref } from 'vue'
import type { CacheCleanupStatus } from '../../../src/features/storage/cache.ts'
import { reply, useCacheCleanupPages, windowStore, type CacheStub } from '../stores/cacheStore.ts'

const original = 'c-a-1', newer = 'c-a-2'
const row = { source: 'download', taskId: '2', outcome: 'failed', code: 'CACHE_OS_13' } as const

// 固定摘要长度，验证页尾跟随已处理数，而非摘要中的问题条数。
function progress(operationId: string, processed: number): CacheCleanupStatus {
  return { operationId, processed, phase: 'cleaning', total: 100, deleted: 0, skipped: 0, failed: processed,
    issues: Array(32).fill('首批问题'), issueCount: processed, rescanId: null }
}

function nativePage(operationId: string, offset: number, processed: number) {
  // 宿主只公开已经处理的稳定前缀，未到达的页尾不会提前提供游标。
  const end = Math.min(offset + 50, processed)
  const items = Array.from({ length: end - offset }, (_, index) =>
    ({ ...row, id: String(offset + index), reason: '权限故障 ' + (offset + index) }))
  return reply({ operationId, items, next: end < processed ? end : null })
}

function detailsFor(t: TestContext, status: Ref<CacheCleanupStatus>, cleanPage: CacheStub['cleanPage']) {
  // 通过页面真正使用的独立作用域挂载，离开后不继续发送页查询。
  windowStore(t, { cleanPage })
  const scope = effectScope()
  t.after(() => scope.stop())
  const details = scope.run(() => useCacheCleanupPages(status))
  assert.ok(details)
  // 展开触发首次读取，后续读页都由实际的 Vue 监听器调度。
  details.expanded.value = true
  return details
}

test('尾页跟随真实进度，快速计数合并为一次补读，跨页保留摘要之外的问题', async t => {
  const status = ref(progress(original, 20))
  const first = Promise.withResolvers<ReturnType<typeof nativePage>>()
  const requests: number[] = []
  // 首次读页人为延迟，后续请求都按最新进度回传，与宿主页读取语义一致。
  const details = detailsFor(t, status, (id, offset) => {
    const count = requests.push(offset)
    return count === 1 ? first.promise : nativePage(id, offset, status.value.processed)
  })
  await turn()
  // 本页填满后再推进一次，否则当前为空的下一页游标会一直禁用。
  status.value = progress(original, 50)
  await turn()
  status.value = progress(original, 74)
  await turn()
  assert.deepEqual(requests, [0])
  first.resolve(nativePage(original, 0, 20))
  await turn()
  const next = details.result.value?.next
  assert.equal(next, 50)
  details.change(next)
  await turn()
  assert.equal(details.result.value?.items.at(-1)?.reason, '权限故障 73')
  // 尾页即使已经加载，也要跟随新处理的项目增长。
  status.value = progress(original, 82)
  await turn()
  assert.equal(details.result.value?.items.at(-1)?.id, '81')
  // 收起详情后，即使仍显示清理进度也不需要读取新的尾行。
  details.expanded.value = false
  status.value = progress(original, 90)
  await turn()
  assert.deepEqual(requests, [0, 0, 50, 50])
})

test('旧操作迟到的页和错号回执都不能覆盖当前操作，重试仍读取当前游标', async t => {
  const status = ref(progress(original, 1))
  const old = Promise.withResolvers<ReturnType<typeof nativePage>>()
  let mismatch = true
  const requests: [string, number][] = []
  const details = detailsFor(t, status, (id, offset) => {
    requests.push([id, offset])
    if (id === original) return old.promise
    return nativePage(mismatch ? original : id, offset, 3)
  })
  await turn()
  status.value = progress(newer, 3)
  await turn()
  // 切换编号时前一个调用仍在进行，两个旧号回执都不得成为可见结果。
  old.resolve(nativePage(original, 0, 1))
  await turn()
  const stalePage = details.result.value
  assert.equal(stalePage, undefined)
  assert.match(details.failure.value, /无法读取逐项清理结果/)
  mismatch = false
  await details.queuePage()
  assert.equal(details.result.value?.operationId, newer)
  assert.equal(details.failure.value, '')
  assert.deepEqual(requests, [[original, 0], [newer, 0], [newer, 0]])
})
