import assert from 'node:assert/strict'
import test from 'node:test'
import { watch } from 'vue'
import { cleanupIssueMessages, formatCleanupReason, translateCacheReason,
  type CacheCleanupStatus, type CacheStatus, type ScanPhase } from '../../../src/features/storage/cache.ts'
import { translate } from '../../../src/shared/translate.ts'
import { reply, windowStore, type CacheRow } from './cacheStore.ts'

// 用独立执行号和重扫号区分这次清理与标准扫描路径。
const operationId = '1-20-1'
const report = (phase: ScanPhase, processed: number) => reply({ operationId, phase, processed, issueCount: 0, issues: [] })

test('盘点显示真实进度，仍可查阅部分结果，翻页失败保留选中和原页', async t => {
  const initial: CacheRow[] = [{ id: '0', count: 1, selectable: true, state: 'Safe' }, { id: '1', count: 1, selectable: false, state: 'Unknown' }]
  const next: CacheRow[] = [{ id: '50', count: 1, selectable: true, state: 'Safe' }]
  const positions: number[] = []
  let polls = 0, failNext = true
  const { store, diagnostics, notices } = windowStore(t, {
    scan: () => reply({ operationId }),
    status(id) {
      assert.equal(id, operationId)
      // 原因码可稀疏；只有带有效代码的那条改用界面本地化文本。
      return ++polls === 1 ? report('scanning', 17) : reply({
        ...report('partial', 51).value,
        issueCount: 2, issues: ['legacy lock message', 'EIO: /cache $&'], issueCodes: ['cache.reason.resourceBusy', null],
      })
    },
    summary: () => reply({ files: 51, allocated: '9007199254740993' }),
    page(id, offset) {
      // 首次读取下一页失败；重试必须仍使用同一扫描号和原游标。
      assert.equal(id, operationId)
      positions.push(offset)
      if (!offset) return reply({ items: initial, next: 50 })
      return failNext ? { error: '一时无法读取' } : reply({ items: next, next: null })
    },
  })
  // 观察首次可显示的进度，测试无需猜测轮询时延。
  const progress = new Promise<CacheStatus | undefined>(resolve => watch(() => store.status, resolve, { once: true }))
  assert.equal(store.phase, 'unscanned')
  const running = store.scan()
  assert.equal((await progress)?.processed, 17)
  assert.equal(store.phase, 'scanning')
  const pendingSummary = store.summary
  assert.equal(pendingSummary, undefined)
  await running
  assert.equal(store.phase, 'partial')
  assert.deepEqual(notices[0]?.[2].split('\n').slice(-2), ['资源目录或恢复区的业务锁忙', 'EIO: /cache $&'])
  // 部分结果仍保留精确容量，只有宿主标为可选的行才允许勾选。
  assert.equal(store.summary?.allocated, '9007199254740993')
  assert.equal(store.toggle('1', true), false)
  assert.equal(store.toggle('0', true), true)
  await store.readPage(50)
  assert.equal(store.offset, 0)
  assert.deepEqual(store.page?.items, initial)
  const failure = store.readFailure
  assert.ok(failure)
  assert.match(failure.text, /^无法读取此页/)
  // 用户提示和记录的诊断关联同一事件，避免把翻页错误误记为扫描失败。
  assert.equal(diagnostics.length, 1)
  assert.equal(diagnostics[0]?.event, 'cache_page')
  assert.ok(diagnostics[0]?.operationId)
  assert.ok(failure.text.includes(diagnostics[0].operationId))
  failNext = false
  await failure.retry()
  assert.equal(store.offset, 50)
  assert.deepEqual(store.page?.items, next)
  assert.equal(store.readFailure, undefined)
  // 跨页仍选中首屏项目；重新扫描之前编号和已显示的页属于同一份快照。
  assert.deepEqual([...store.selected], ['0'])
  assert.deepEqual(positions, [0, 50, 50])
})

test('扫描失败清空前一轮选择，与下一次验证成功的空盘点区分', async t => {
  const first: CacheRow[] = [{ id: '0', count: 1, selectable: true, state: 'Safe' }]
  let scan = 0
  // 在同一窗口重复扫描以便观察选择是否跟随快照失效。
  const { store, notices } = windowStore(t, {
    scan: () => { scan++; return reply({ operationId }) },
    // 故意重用扫描号，确认页面根据本轮结果而不是编号变化清除旧选择。
    status: () => report(scan === 2 ? 'failed' : 'complete', 0),
    summary: () => reply({ items: scan === 1 ? 1 : 0 }),
    page: () => reply({ items: scan === 1 ? first : [], next: null }),
  })
  await store.scan()
  assert.ok(store.toggle('0', true))
  // 原生终态失败时不能残留旧的容量数字或误报为本轮空目录。
  await store.scan()
  assert.equal(store.phase, 'failed')
  assert.equal(store.selected.size, 0)
  const { page, summary } = store
  assert.equal(page, undefined)
  assert.equal(summary, undefined)
  // 重试得到可核实的空集合，界面才可以展示精确的零文件结果。
  await store.scan()
  assert.equal(store.phase, 'complete')
  assert.equal(store.summary?.items, 0)
  assert.deepEqual(store.page?.items, [])
  assert.deepEqual(notices, [
    ['success', '临时文件清理', '扫描完成'],
    ['error', '临时文件清理', `扫描失败 [诊断 ${operationId}]`],
    ['success', '临时文件清理', '扫描完成\n当前范围未发现项目。'],
  ])
})

const cleanupId = '1-20-2', rescanId = '1-20-3'
const pending: CacheCleanupStatus = { operationId: cleanupId, phase: 'cleaning', total: 3, processed: 1, deleted: 1, skipped: 0, failed: 0,
  issues: [], issueCount: 0, rescanId: null }

test('安全清理使用零字节候选，锁住重复提交并只读取宿主重新扫描的快照', async t => {
  const commands: [string, string?, number?][] = []
  const first: CacheRow[] = [{ id: '0', count: 1, selectable: true, state: 'Safe' }]
  const complete: CacheCleanupStatus = { ...pending, phase: 'complete', processed: 3, skipped: 1, failed: 1, issueCount: 2,
    issues: ['文件已被替换', '目录只读'], rescanId }
  let polls = 0
  const { store, currentRoute, notices } = windowStore(t, {
    scan() { commands.push(['scan']); return reply({ operationId }) },
    status: id => reply({ ...report('complete', 0).value, operationId: id }),
    // 空文件仍是安全项。新快照不再发布已删除的条目，无需从旧页扣除字节。
    summary: id => reply({ safe: '0', safeItems: id === operationId ? 1 : 0 }),
    page: (id, offset) => { commands.push(['page', id, offset]); return reply({ items: id === operationId ? first : [], next: null }) },
    cleanSafe(id) { commands.push(['cleanSafe', id]); return reply({ operationId: cleanupId }) },
    cleanStatus(id) { assert.equal(id, cleanupId); return reply(++polls === 1 ? pending : complete) },
  })
  await store.scan()
  assert.equal(store.scanId, operationId)
  assert.equal(store.canCleanSafe, true)
  assert.equal(store.toggle('0', true), true)
  const progress = new Promise<CacheCleanupStatus | undefined>(resolve => watch(() => store.cleanup, resolve, { once: true }))
  const running = store.cleanSafe()
  assert.deepEqual(await progress, pending)
  // 一旦写请求开始，进度可以继续读，但提交使用的旧选择已经失效。
  assert.equal(store.cleaning, true)
  assert.equal(store.selected.size, 0)
  // 进度回执仍在路上时，扫描、翻页和第二次清理都不可抢占当前操作。
  await Promise.all([store.scan(), store.readPage(50), store.cleanSafe()])
  currentRoute.value = { name: 'settings', query: { section: 'appearance' } }
  await running
  // 新快照只替换扫描区，清理汇总和两项明细仍对应原执行号。
  assert.deepEqual(store.cleanup, complete)
  // 自动跟随的重扫不再发一条扫描成功通知，部分失败始终带清理批次的诊断号。
  assert.deepEqual(notices, [
    ['success', '临时文件清理', '扫描完成'],
    ['warning', '临时文件清理', `清理完成，部分项目处理失败。 [诊断 ${cleanupId}]\n文件已被替换\n目录只读`],
  ])
  assert.equal(store.cleaning, false)
  assert.equal(store.scanId, rescanId)
  assert.equal(store.canCleanSafe, false)
  assert.deepEqual(store.page?.items, [])
  assert.deepEqual(commands, [['scan'], ['page', operationId, 0], ['cleanSafe', operationId], ['page', rescanId, 0]])
})

function safeBridge() {
  // 用同一份确实有安全项的快照测试 IPC 中断、重试结果和旧编号处置。
  return { scan: () => reply({ operationId }), status: () => report('complete', 0),
    summary: () => reply({ safe: '4096', safeItems: 1 }), page: () => reply({ items: [], next: null }) }
}

test('清理状态中断后只续读原执行号，保留失败原因并使旧页失效', async t => {
  let started = 0, polls = 0
  const failed: CacheCleanupStatus = { ...pending, phase: 'failed', issueCount: 2, issues: ['执行受阻', '未能开始重扫'] }
  const { store, notices } = windowStore(t, {
    ...safeBridge(),
    cleanSafe() { started++; return reply({ operationId: cleanupId }) },
    cleanStatus(id) { assert.equal(id, cleanupId); return ++polls === 1 ? { error: '状态断开' } : reply(failed) },
  })
  await store.scan()
  await store.cleanSafe()
  assert.equal(store.canRetryCleanup, true)
  assert.equal(store.canCleanSafe, false)
  assert.equal(store.scanId, null)
  assert.match(store.cleanupFailure, /^无法读取清理进度/)
  // 即使上次的盘点曾有可选项，续读也不会重新提交删除请求。
  await store.cleanSafe()
  await store.retryCleanup()
  assert.equal(started, 1)
  // 得到终态后再尝试恢复也不会重复读取或替换清理回执。
  await store.retryCleanup()
  assert.equal(polls, 2)
  assert.equal(store.canRetryCleanup, false)
  assert.deepEqual(store.cleanup, failed)
  assert.deepEqual(notices, [
    ['success', '临时文件清理', '扫描完成'],
    ['error', '临时文件清理', `清理失败 [诊断 ${cleanupId}]\n执行受阻\n未能开始重扫\n请重新扫描以刷新占用。`],
  ])
  assert.equal(store.summary, undefined)
})

test('过期的清理回执显示原因，续读仍不重新执行清理', async t => {
  let started = 0
  const reads: string[] = []
  const { store } = windowStore(t, {
    ...safeBridge(),
    cleanSafe() { started++; return reply({ operationId: cleanupId }) },
    cleanStatus(id) { reads.push(id); return { error: 'expired cleanup', errorCode: 'CACHE_CLEANUP_EXPIRED', operationId: cleanupId } },
  })
  await store.scan()
  await store.cleanSafe()
  // 已有宿主诊断号时沿用它，不因为查询失败再另建一个号。
  assert.equal(store.cleanupFailure, `清理操作号已过期。 [诊断 ${cleanupId}]`)
  assert.equal(store.canRetryCleanup, true)
  await store.retryCleanup()
  assert.equal(started, 1)
  assert.deepEqual(reads, [cleanupId, cleanupId])
})

test('无法确认启动的清理需要新快照，页面不会重发旧清理请求', async t => {
  let started = 0
  const { store, notices } = windowStore(t, {
    ...safeBridge(), cleanSafe() { started++; return { error: '执行回执中断' } },
  })
  await store.scan()
  await store.cleanSafe()
  // 此时宿主可能已收到写操作，但页面没有可查询的执行号。
  assert.equal(store.canRetryCleanup, false)
  assert.equal(store.canCleanSafe, false)
  assert.equal(store.scanId, null)
  assert.equal(store.cleanupFailure, '')
  assert.deepEqual(notices.map(([type, title]) => [type, title]), [['success', '临时文件清理'], ['warning', '临时文件清理']])
  assert.match(notices[1]![2], /^无法确认清理结果/)
  await store.cleanSafe()
  await store.retryCleanup()
  assert.equal(started, 1)
  // 只有主动重扫得到新的已确认快照，安全清理资格才可恢复。
  await store.scan()
  assert.equal(store.canCleanSafe, true)
})

test('清理明细翻译发行版内置原因并保留系统诊断的原始文本', () => {
  const t = translate.bind(null, 'en')
  assert.equal(formatCleanupReason({ code: 'CACHE_ABSENT', reason: '原文件已不存在' }, t), 'The original file no longer exists.')
  const kept = { code: 'CACHE_RECHECK', reason: '业务复核要求保留：opaque', reasonCode: 'cache.reason.keptAfterVerification',
    reasonParams: { reason: 'opaque $&' } }
  assert.equal(formatCleanupReason(kept, t), 'Verification requires keeping this item — opaque $&')
  assert.equal(translateCacheReason({ reasonCode: 'cache.reason.logInUse' }, t), 'The log file is in use.')
  const wrapped = { ...kept, reasonParams: { ...kept.reasonParams, detailCode: 'cache.reason.logInUse' } }
  assert.equal(formatCleanupReason(wrapped, t), 'Verification requires keeping this item — The log file is in use.')
  // 系统诊断的标点和美元符号都按原文展示。
  const opaque = { code: 'CACHE_OS_5', reason: 'I/O error $&', reasonCode: 'cache.reason.notInCatalog' }
  assert.equal(formatCleanupReason(opaque, t), 'I/O error $&')
  const summary = {
    issues: ['raw first issue', 'raw second issue', 'other issue: /test/path'],
    issueDetails: [{ id: '5', ...opaque }, { id: '6', ...kept }, null],
  }
  // 结构化明细与批次摘要分开展示，摘要不会重复列出已归属项目的两个问题。
  assert.deepEqual(cleanupIssueMessages(summary, t, 'item'), [
    'Item 5 — I/O error $&', 'Item 6 — Verification requires keeping this item — opaque $&',
  ])
  assert.deepEqual(cleanupIssueMessages(summary, t, 'batch'), ['other issue: /test/path'])
})
