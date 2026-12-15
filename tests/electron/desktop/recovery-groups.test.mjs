import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { publicReply } from '../../../electron/ipc/recovery/metadata-protocol.mjs'

// 直接执行恢复页的展示投影，仅补齐 Node 缺少的 Nuxt 别名和相对扩展名。
const hooks = registerHooks({ resolve(name, context, next) {
  if (name === './recoveryBrowserSource') return next(name + '.ts', context)
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
const {
  browserCheckReceipt, buildDefaultExpansion, buildRecoveryGroups, collectAttentionEntries,
  itemNeedsAttention, needsOriginalGameSite, normalizeRecoveryKind, resolveGroupId, summarizeRecoveryHealth,
} = await import('../../../src/components/settings/maintenance/recoveryGroups.ts')
hooks.deregister()

const digest = 'a'.repeat(64)
const waiting = 'runtime-pending'
const recheck = 'dataRecovery.reason.browserSourceRecheck'
const locked = { reason: 'dataRecovery.reason.resourceBusy' }

// 记录保留原始键，避免仅凭种类合并不同项目。
function item(kind, state = 'consistent', update = {}) {
  const key = update.key ?? kind
  return { kind, state, key, id: kind + '/' + key, fields: [], source: 'trusted', generation: 1, actions: [], ...update }
}

// 摘要与详情共用同一组经过展示规则处理的记录。
function health(items, fields = {}) {
  const report = { mode: 'normal', pending: false, items, ...fields }
  return summarizeRecoveryHealth(report, buildRecoveryGroups(items))
}

test('恢复页稳定分组，凭据按排除项展示且不修改缓存报告', () => {
  // 旧缓存由 Rust 统一解释，页面不可再次改写回执。
  const credential = Object.freeze(item('credential', 'excluded', { reason: 'dataRecovery.reason.credentialExcluded' }))
  const records = [
    item('future-record'), item('download-history'), item('migoto_importer_options'), item('game-launch-profiles'),
    item('config-global'), credential, item('config', 'changed'), item('layout'), item('database', 'missing'),
  ]
  const { groups } = buildRecoveryGroups(records)
  assert.equal(normalizeRecoveryKind('game-launch_profiles'), 'gameLaunchProfiles')
  assert.equal(resolveGroupId('constructor'), 'other')
  assert.deepEqual(groups.map(g => g.id), ['core', 'config', 'games', 'components', 'browser', 'other'])
  // 原始清单中健康项排在前面，展开时异常子组优先显示。
  assert.deepEqual(groups[0].clusters.map(c => c.kind), ['database', 'layout'])
  assert.equal(groups[1].items[1], credential)
  const expanded = buildDefaultExpansion(groups)
  assert.deepEqual(expanded.groups, { core: true, config: true, games: false, components: false, browser: false, other: false })
  assert.equal(expanded.clusters.layout, false)
  assert.equal(expanded.clusters.database, true)
  assert.equal(expanded.clusters['game-launch-profiles'], true)
  // 排除项既不能抬高已核验数，也不能进入异常中心。
  assert.deepEqual(health(records, { startedAt: 20, closedAt: 22 }), {
    totalCount: 9, protectedCount: 8, consistentCount: 6, attentionCount: 2, waitingCount: 0,
    excludedCount: 1, consistency: 'attention', latestCheckAt: 22000, latestCheckSource: 'closed',
  })
})

test('同一浏览器来源的不同角色共用一次复查，资源锁及未观测来源各自独立', () => {
  const items = [
    item('browser', waiting, { key: 'legacy-source', generation: 0, unobservedBrowser: true }),
    item('browser-bookmarks', waiting, { key: digest, reason: recheck, browserSource: digest }),
    item('browser-mod-preferences', waiting, { key: digest, reason: recheck, browserSource: digest }),
    item('browser-draft', waiting, { key: digest + ':preview', reason: recheck, browserSource: digest }),
    item('browser-draft', waiting, { key: digest + ':game:sample', reason: recheck, browserSource: digest }),
    item('resource', waiting, locked),
  ]
  const inventory = buildRecoveryGroups(items)
  assert.deepEqual(inventory.pendingBrowserSources, ['legacy-source'])
  assert.deepEqual(inventory.browserSources, new Map([[digest, new Set(['browser-bookmarks', 'browser-mod-preferences', 'browser-draft'])]]))
  // 详情按记录数展示，摘要只统计有独立操作的等待项。
  assert.deepEqual(inventory.groups.map(g => [g.id, g.waitingCount]), [['config', 1], ['browser', 4]])
  assert.deepEqual(collectAttentionEntries(inventory.groups), [])
  assert.deepEqual(health(items, { startedAt: 12, closedAt: 12, consistency: 'waiting' }), {
    totalCount: 5, protectedCount: 5, consistentCount: 0, attentionCount: 0, waitingCount: 3,
    excludedCount: 0, consistency: 'waiting', latestCheckAt: 12000, latestCheckSource: 'started',
  })
  // 只读宿主签发的来源标记。原因翻译、断句都不能控制复查按钮。
  assert.equal(itemNeedsAttention({ ...items[1], reason: '任意提示。' }), false)
  assert.equal(itemNeedsAttention({ ...items[1], browserSource: undefined }), true)
})

test('异常中心优先展示冲突和未结算回执，游戏原址提示只跟随指定原因', () => {
  const items = [
    item('config', 'added'), item('installed-game', 'unavailable'), item('browser', waiting),
    item('layout', 'corrupted'), item('metadata', 'consistent', { receiptState: 'awaitingCheck' }),
    item('session', 'consistent', { receiptState: 'unavailable' }), item('resource', 'changed', { receiptState: 'conflict' }),
  ]
  // 同级异常仍按大类顺序排列，避免排序改变后跳转到其他组。
  const entries = collectAttentionEntries(buildRecoveryGroups(items).groups)
  assert.deepEqual(entries.map(e => [e.item.kind, e.severity]), [
    ['resource', 5], ['layout', 4], ['metadata', 4], ['session', 4], ['installed-game', 3], ['config', 2], ['browser', 1],
  ])
  assert.equal(entries[4].groupId, 'games')
  assert.equal(entries[4].groupTitleKey, 'dataRecovery.group.games')
  assert.equal(health(items).consistentCount, 0)
  // 同名原因不能将游戏配置项误判为必须接回原始磁盘的安装任务。
  for (const suffix of ['Volume', 'Directory', 'Receipt', 'CacheDirectory']) {
    const reason = 'dataRecovery.reason.game' + suffix
    assert.equal(needsOriginalGameSite({ ...items[1], reason }), true)
    assert.equal(needsOriginalGameSite(item('config-game', 'missing', { reason })), false)
  }
  assert.equal(needsOriginalGameSite(items[1]), false)
})

test('复查标记和一致性结论只消费宿主回执，不从键或运行模式补全', () => {
  const good = [item('database')]
  assert.equal(health(good).consistency, 'attention')
  assert.equal(health(good).latestCheckAt, null)
  for (const consistency of ['empty', 'healthy', 'partialPrivate', 'waiting', 'attention', 'pendingPlan']) {
    assert.equal(health(good, { consistency }).consistency, consistency)
  }
  // 启动故障独立于报告；只在当前页面展示警告，不修改原始结论。
  assert.equal(health(good, { consistency: 'healthy', startupNotices: [item('metadata')] }).consistency, 'attention')
})

test('IPC 只转交已知复查字段，过长任务号、错误摘要、假标记和无效结论被拒绝', () => {
  const verifyGame = { game: 'sample', job: '9223372036854775807' }
  const status = { mode: 'normal', pending: false, consistency: 'waiting' }
  const display = item('installed-game', 'changed', { verifyGame })
  const current = item('browser-draft', waiting, { browserSource: digest })
  const offline = item('browser-bookmarks', 'unavailable', { browserOffline: true })
  const pending = item('browser', waiting, { unobservedBrowser: true })
  const items = [{ ...display, verifyGame: { ...verifyGame, path: 'private' } }, current, offline, pending]
  const reply = publicReply('status', { ...status, items })
  assert.deepEqual(reply, { ...status, items: [display, current, offline, pending] })
  for (const invalid of [{ verifyGame: { ...verifyGame, job: '9223372036854775808' } }, { browserSource: 'bad' },
    { browserOffline: false }, { unobservedBrowser: 'true' }]) {
    assert.throws(() => publicReply('status', { ...status, items: [invalid] }))
  }
  assert.throws(() => publicReply('status', { ...status, consistency: 'other', items: [] }))
})

test('浏览器复查回执按用户选中的种类和键去重，缺失和未核验项不会计为成功', () => {
  const targets = ['browser-bookmarks', 'browser-draft', 'browser-mod-preferences'].map(kind => item(kind, waiting, { key: digest }))
  // 未完成离线读取时没有报告，不应捏造任何核验计数。
  for (const outcome of ['busy', 'unavailable']) assert.deepEqual(browserCheckReceipt(targets, { outcome }), { outcome, targets })
  const verified = { ...targets[0], state: 'consistent' }
  const choice = { ...targets[1], state: 'changed', actions: ['restore'] }
  const report = { items: [verified, verified, choice, item('browser-mod-preferences')] }
  const result = browserCheckReceipt(targets, { outcome: 'partial', report })
  assert.deepEqual(result, { outcome: 'partial', targets, counts: { consistent: 1, decisions: 1, unresolved: 1 } })
  // 旧回执、残留原因、不可选动作和未知当前状态都不能证明已经核验。
  report.items = [{ ...verified, receiptState: 'conflict' }, { ...verified, reason: recheck },
    { ...choice, actions: ['keep'] }, { ...choice, state: 'unavailable' }]
  assert.deepEqual(browserCheckReceipt(targets, { outcome: 'checked', report }).counts, { consistent: 0, decisions: 0, unresolved: 3 })
  report.items.push({ ...choice, actions: ['accept'] })
  assert.equal(browserCheckReceipt(targets, { outcome: 'checked', report }).counts.decisions, 1)
})
