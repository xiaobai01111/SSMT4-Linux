import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { setImmediate as later } from 'node:timers/promises'
import { test } from 'node:test'
import { runInNewContext } from 'node:vm'
import { IDBFactory, IDBObjectStore } from 'fake-indexeddb'
import { bindBrowserStorage, storageOrigin } from '../../desktop/browser-storage.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { accessBookmarks } from '../../../src/features/storage/bookmarks.ts'
import { BrowserSaveUnprotected, browserRecords, checkBrowserStorage, writeDraftStorage } from '../../../src/features/storage/browser.ts'
import { parseProfile, profileDefaults } from '../../../src/features/games/profile.ts'
import { modPreferenceDefaults, writeModPreferences } from '../../../src/features/mods/model.ts'
import { browserStorageSource } from '../../../src/shared/browser-storage/records.mjs'
import { webAddress } from '../../../src/shared/web-address.ts'
import runtime from '../../shared/game-runtime-defaults.json' with { type: 'json' }

const one = { id: 3, name: 'One', url: 'https://one.example/' }
const two = { id: 7, name: 'Two', url: 'https://two.example/' }
const empty = { records: {}, unreadable: [], credentials: [] }
const draftKey = 'ssmt4.game-settings.v1:game:my-game'
const modKey = 'ssmt4.mod-preferences.v1'

function storage(initial = []) {
  const entries = new Map(initial)
  return {
    get length() { return entries.size },
    key: index => [...entries.keys()][index] ?? null,
    getItem: key => entries.get(key) ?? null,
    setItem: (key, value) => entries.set(key, value),
    removeItem: key => entries.delete(key),
  }
}

// 只注入浏览器 API 与原生回执；业务保存和错误传播仍使用实际模块。
function renderer(t, run = async action => action === 'prepare' ? { change: 'receipt' } : { ok: true }) {
  const local = storage()
  const idb = new IDBFactory()
  const calls = []
  let notify
  // 回执顺序用于区分事务已提交、尚未提交，以及已保存但未受保护。
  const bridge = {
    request: async (action, payload) => {
      calls.push([action, payload])
      if (['start', 'check', 'close'].includes(action)) return { mode: 'normal' }
      return run(action, payload)
    },
    onClose: callback => { notify = callback },
  }
  // Web Locks 固定在单个模拟页面；每个测试收尾时恢复原进程全局对象。
  for (const [key, value] of Object.entries({ window: { localStorage: local, ssmt4BrowserStorage: bridge }, indexedDB: idb,
    navigator: { locks: { request: (_name, callback) => callback() } } })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key)
    Object.defineProperty(globalThis, key, { value, configurable: true })
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : Reflect.deleteProperty(globalThis, key))
  }
  return { local, idb, calls, notify: phase => notify(phase) }
}

const snapshot = (idb, local = storage()) => browserRecords.snapshot({ idb, local: () => local })

test('temporary rescue profile does not acknowledge persistent bookmarks, Mod settings or drafts', async t => {
  const { local, idb } = renderer(t)
  delete window.ssmt4BrowserStorage
  window.ssmt4Desktop = { recovery: true }
  // 隔离档案不能把写入退回到临时浏览器存储，并告诉页面已持久化。
  const denied = { message: 'BROWSER_STORAGE_WRITE_UNAVAILABLE' }
  await assert.rejects(accessBookmarks({ next: one }), denied)
  assert.throws(() => writeDraftStorage(draftKey, '{}'), denied)
  assert.throws(() => writeModPreferences(modPreferenceDefaults()), denied)
  assert.equal(local.length, 0)
  assert.deepEqual(await idb.databases(), [])
})

test('strict reads do not create a bookmark database, and invalid or duplicate rows are not filtered', async () => {
  const idb = new IDBFactory()
  // 不存在与损坏是不同现场；只读核对不得因查询而创建空库。
  assert.deepEqual(await snapshot(idb), empty)
  assert.deepEqual(await idb.databases(), [])
  // 一条坏行使整组收藏不可用，不能用过滤后的子集更新可信版本。
  assert.throws(() => browserRecords.bookmarks([one, { ...two, url: one.url }]))
  assert.throws(() => browserRecords.bookmarks([{ ...one, url: 'file:///private' }]))
  await browserRecords.idbAccess(idb, 'readwrite', store => browserRecords.result(store.add({ ...one, name: null })))
  assert.deepEqual(await snapshot(idb), { ...empty, unreadable: ['bookmarks'] })
})

test('bookmark writes wait for transaction success; failed first prepare aborts the store creation', async t => {
  let prepared = false
  const { idb, calls } = renderer(t, async action => {
    if (action === 'prepare') return prepared ? { change: 'receipt' } : null
    // finish 到达原生端时，从独立事务就能读到已提交的收藏。
    const observed = await snapshot(idb)
    assert.equal(observed.records.bookmarks.links[0].name, one.name)
    return { ok: true }
  })
  await checkBrowserStorage('start')
  // 第一次写入前 prepare 失败，必须回滚新建的收藏表和数据库。
  await assert.rejects(accessBookmarks({ next: one }), { message: 'BROWSER_STORAGE_PREPARE_FAILED' })
  assert.deepEqual(await idb.databases(), [])
  assert.deepEqual(calls.map(([action]) => action), ['start', 'prepare'])
  prepared = true
  assert.equal((await accessBookmarks({ next: one }))[0].name, one.name)
  assert.deepEqual(calls.map(([action]) => action), ['start', 'prepare', 'prepare', 'finish'])
  assert.equal(calls[2][1].before, null)
})

test('a bookmark transaction abort after prepare does not send finish or change the source', async t => {
  const { calls } = renderer(t)
  await checkBrowserStorage('start')
  const saved = await accessBookmarks({ next: one })
  // 在实际收藏事务的异步请求之后触发中止，确保 prepare 已执行。
  const originalCount = IDBObjectStore.prototype.count
  IDBObjectStore.prototype.count = function (...args) {
    const request = originalCount.apply(this, args)
    queueMicrotask(() => this.transaction.abort())
    return request
  }
  t.after(() => { IDBObjectStore.prototype.count = originalCount })
  // 只有上一个成功事务产生 finish；后续中止不改变现场。
  await assert.rejects(accessBookmarks({ next: two }))
  assert.deepEqual(calls.map(([action]) => action), ['start', 'prepare', 'finish', 'prepare'])
  assert.deepEqual(await accessBookmarks(), saved)
})

test('bookmark restore preserves trusted IDs, rolls back stale/invalid changes and never replaces an authenticated link', async () => {
  const idb = new IDBFactory()
  const privateLink = { id: 10, name: 'Private', url: 'https://private.example/?token=DO_NOT_ARCHIVE' }
  // 认证 URL 留在原库，恢复记录只保留其字段角色。
  await browserRecords.idbAccess(idb, 'readwrite', async store => {
    await browserRecords.result(store.add(one))
    await browserRecords.result(store.add(privateLink))
  })
  const before = (await snapshot(idb)).records.bookmarks
  assert.deepEqual(before, { formatVersion: 1, links: [one], needsConfiguration: ['urls'] })
  const after = { formatVersion: 1, links: [two] }
  // 拒绝过期基线、重复 URL 和可能清空受保护链接的删除。
  await assert.rejects(browserRecords.restoreBookmarks(idb, { before: null, after }))
  await assert.rejects(browserRecords.restoreBookmarks(idb, { before, after: { ...after, links: [one, { ...two, url: one.url }] } }))
  assert.deepEqual((await snapshot(idb)).records.bookmarks, before)
  await assert.rejects(browserRecords.restoreBookmarks(idb, { before, after: null }))
  // 预检和发布使用相同规则，预检不能修改本地数据库。
  await browserRecords.restoreBookmarks(idb, { before, after, verifyOnly: true })
  assert.deepEqual((await snapshot(idb)).records.bookmarks, before)
  await browserRecords.restoreBookmarks(idb, { before, after })
  assert.deepEqual((await snapshot(idb)).records.bookmarks, { ...after, needsConfiguration: ['urls'] })
  // 回读原始表，防止快照过滤掩盖真实凭据被删除的错误。
  const rows = await browserRecords.idbAccess(idb, 'readonly', store => browserRecords.result(store.getAll()))
  assert.deepEqual(rows, [two, privateLink])
})

test('Mod preference validation checks original fields and a failed local write never confirms', async t => {
  const { local, calls } = renderer(t)
  await checkBrowserStorage('start')
  const prefs = { ...modPreferenceDefaults(), localSort: 'name' }
  // 模拟浏览器配额耗尽；prepare 已有回执，也不能发送 finish。
  local.setItem = () => { throw new DOMException('Quota exceeded', 'QuotaExceededError') }
  await assert.rejects(writeModPreferences(prefs), { name: 'QuotaExceededError' })
  assert.deepEqual(calls.map(([action]) => action), ['start', 'prepare'])
  assert.equal(local.getItem(modKey), null)
  // 用独立现场模拟外部写入；真值字符串不能被悄悄转换成布尔值。
  const damaged = JSON.stringify({ ...prefs, showModDetails: 'true' })
  const damagedStore = storage([[modKey, damaged]])
  assert.deepEqual((await snapshot(new IDBFactory(), damagedStore)).unreadable, ['mod-preferences'])
  assert.throws(() => browserRecords.restoreLocal({ role: 'mod-preferences', before: null,
    after: { formatVersion: 1, preferences: { ...prefs, showModDetails: 'true' } } }, storage()))
})

test('draft recovery keeps explicit defaults, excludes credentials and does not touch saved profiles or arbitrary storage keys', async t => {
  const { idb, local, calls } = renderer(t, async () => ({ change: 'receipt' }))
  local.setItem('github.token', 'unrelated-secret')
  local.setItem('game-launch-profiles', 'native-owned')
  await checkBrowserStorage('start')
  const draft = { launch: { args: '--token private-argument', env: [{ key: 'NEXUS_API_KEY', value: 'private-env' }, { key: 'LANG', value: 'zh_CN' }], migotoEnabled: false } }
  // finish 没有返回成功，草稿仍保留在页面存储而不是重复执行保存。
  const draftText = JSON.stringify(draft)
  await assert.rejects(writeDraftStorage(draftKey, draftText), BrowserSaveUnprotected)
  const packageText = JSON.stringify(calls)
  for (const secret of ['private-argument', 'private-env', 'unrelated-secret', 'native-owned']) assert.ok(!packageText.includes(secret))
  // 只将可恢复字段放入快照；恢复并不接触另一个原生配置的键。
  const before = (await snapshot(idb, local)).records['draft:game:my-game']
  assert.deepEqual(before, { formatVersion: 1, draft: { launch: { env: [{ key: 'LANG', value: 'zh_CN' }], migotoEnabled: false } }, needsConfiguration: ['arguments', 'environment'] })
  browserRecords.restoreLocal({ role: 'draft:game:my-game', before,
    after: { formatVersion: 1, draft: { launch: { migotoEnabled: true } } } }, local)
  const actual = JSON.parse(local.getItem(draftKey))
  // 明确接受当前值或恢复旧草稿，都不授权覆盖留在当前档案的密钥。
  assert.equal(actual.launch.migotoEnabled, true)
  assert.equal(actual.launch.args, draft.launch.args)
  assert.deepEqual(actual.launch.env, [draft.launch.env[0]])
  assert.equal(local.getItem('game-launch-profiles'), 'native-owned')
  assert.throws(() => browserRecords.restoreLocal({ role: 'github.token', before: null, after: null }, local))
})

for (const selected of ['zzmidx12', 'wwmi-dx12']) {
  test(`launch drafts preserve ${selected} and reject unsupported modes before changing storage`, async t => {
    const { idb, local, calls } = renderer(t)
    await checkBrowserStorage('start')
    const role = 'draft:game:my-game'
    const draft = { launch: { migotoMode: selected, migotoEnabled: true } }
    const text = JSON.stringify(draft)
    const defaults = profileDefaults('my-game', 'My Game')
    assert.equal(parseProfile(text, defaults).launch.migotoMode, selected)
    await writeDraftStorage(draftKey, text)
    const saved = (await snapshot(idb, local)).records[role]
    assert.deepEqual(saved, { formatVersion: 1, draft })

    // 不可用模式既不能进入宿主准备事务，也不能由离线备份绕过。
    const invalid = { message: 'BROWSER_STORAGE_INVALID' }
    for (const migotoMode of ['efmi-vulkan', 'wwmi-dx12-rt', 'custom']) {
      const unsupported = { launch: { migotoMode } }
      const json = JSON.stringify(unsupported)
      assert.throws(() => parseProfile(json, defaults), /3DMigoto/)
      await assert.rejects(writeDraftStorage(draftKey, json), invalid)
      assert.throws(() => browserRecords.restoreLocal({ role, before: saved, after: { formatVersion: 1, draft: unsupported } }, local), invalid)
    }
    assert.deepEqual(calls.map(([action]) => action), ['start', 'prepare', 'finish'])
    const persistedDraft = JSON.parse(local.getItem(draftKey))
    assert.deepEqual(persistedDraft, draft)
  })
}

test('offline adapter source runs without application module globals', async () => {
  // 维护页与应用脚本隔离；只给序列化后的适配器真正需要的浏览器对象。
  const source = browserStorageSource(webAddress, runtime)
  const restored = await runInNewContext(`(async () => {
    const adapter = ${source};
    const origin = { idb: indexedDB, local: () => localStorage };
    const role = 'draft:game:my-game';
    const before = (await adapter.snapshot(origin)).records[role] ?? null;
    const after = { formatVersion: 1, draft: { launch: { migotoEnabled: false, migotoMode: 'wwmi-dx12' } } };
    adapter.restoreLocal({ role, before, after }, localStorage);
    return JSON.stringify(await adapter.snapshot(origin));
  })()`, { URL, structuredClone, indexedDB: new IDBFactory(), localStorage: storage() })
  const actual = JSON.parse(restored)
  assert.deepEqual(actual, {
    ...empty, records: { 'draft:game:my-game': { formatVersion: 1, draft: { launch: { migotoEnabled: false, migotoMode: 'wwmi-dx12' } } } },
  })
})

test('close blocks new writes and attests after an in-flight native finish', async t => {
  // 挂起原生 finish，并在同一时刻要求封存与发起另一轮写入。
  let finish
  const { calls, notify } = renderer(t, async action => action === 'prepare' ? { change: 'receipt' } : new Promise(resolve => { finish = resolve }))
  await checkBrowserStorage('start')
  const pending = writeModPreferences(modPreferenceDefaults())
  await later()
  assert.equal(calls.at(-1)[0], 'finish')
  notify('close')
  await assert.rejects(writeModPreferences(modPreferenceDefaults()), { message: 'BROWSER_STORAGE_WRITE_UNAVAILABLE' })
  assert.equal(calls.at(-1)[0], 'finish')
  // 已准备的保存允许收尾；新写入被拒绝后才能取最终快照。
  finish({ ok: true })
  await pending
  await later()
  assert.equal(calls.at(-1)[0], 'close')
})

test('only the trusted main document can attest or write; reload starts a new renderer handshake', async () => {
  const page = 'http://127.0.0.1:3180/'
  const contents = Object.assign(new EventEmitter(), { mainFrame: { url: page }, isDestroyed: () => false })
  let handler, pendingStart, flushes = 0
  const calls = []
  contents.ipc = { handle: (_channel, run) => { handler = run } }
  contents.session = { flushStorageData: () => { flushes++ } }
  // 伪造子帧的 URL 与主帧相同，身份检查仍必须失败。
  const main = () => ({ sender: contents, senderFrame: contents.mainFrame })
  contents.send = (_channel, phase) => { void handler(main(), phase, empty) }
  const binding = bindBrowserStorage(contents, page, { root: '/app', sessionId: 'session', native: async (_root, { args, input }) => {
    const snapshot = JSON.parse(input)
    calls.push([args, snapshot])
    if (args.at(-1) === 'start' && pendingStart) await pendingStart.promise
    // 启动握手只交付资源等待标记，不暴露报告的项目或将其当作档案异常。
    const state = calls.length === 1 ? 'runtime-pending' : 'unavailable'
    return { mode: 'normal', change: null, items: [{ state, reason: 'dataRecovery.reason.resourceBusy' }] }
  } })
  assert.equal(await handler({ sender: contents, senderFrame: { url: page } }, 'start', empty), null)
  contents.mainFrame.url = 'http://127.0.0.1:3181/'
  assert.equal(await handler(main(), 'start', empty), null)
  const inaccessible = await binding.close()
  assert.equal(inaccessible, false)
  contents.mainFrame.url = page
  assert.equal(await handler(main(), 'close', empty), null)
  assert.equal(await handler(main(), 'start', { ...empty, records: { 'draft:game:../../etc': { formatVersion: 1 } } }), null)
  assert.deepEqual(await handler(main(), 'start', empty), { mode: 'normal', resourcePending: true })
  assert.equal(await binding.check(), true)
  assert.equal(await handler(main(), 'start', empty), null)
  // reload 会销毁旧握手；只有新文档完成握手后才允许封存。
  contents.emit('did-start-navigation', {}, page, false, true)
  pendingStart = Promise.withResolvers()
  const started = handler(main(), 'start', empty)
  const closed = binding.close()
  assert.equal(flushes, 0)
  pendingStart.resolve()
  assert.deepEqual(await started, { mode: 'normal' })
  assert.equal(await closed, true)
  assert.equal(flushes, 1)
  assert.equal(calls[0][0][2], 'http://127.0.0.1:3180')
  // 真实端口参与 origin 身份，哈希路由则不会拆出新档案。
  assert.equal(storageOrigin('file:///app/.output/public/index.html#/settings'), 'file://')
  assert.notEqual(storageOrigin('http://127.0.0.1:3181/'), storageOrigin(page))
  assert.throws(() => storageOrigin('https://example.org/'))
})

test('浏览器存储故障只公开诊断号，重试可恢复握手', async () => {
  const page = 'http://127.0.0.1:3180/'
  let invoke, recovery = 0
  const contents = Object.assign(new EventEmitter(), {
    mainFrame: { url: page }, ipc: { handle: (_channel, handler) => { invoke = handler } },
  })
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const snapshot = { ...empty, records: { bookmarks: { formatVersion: 1, material: 'private-browser-record' } } }
  let result
  bindBrowserStorage(contents, page, { root: '/app', sessionId: 'session', onRecovery: () => recovery++,
    native: async (_root, { input }, operationId) => {
      if (result) return result
      // 助手的原因和额外字段可能含私有载荷，禁止跟随原生事件传给写者。
      throw Object.assign(new Error(input), { operationId: operationId ?? 'offline-helper-id', native: {
        operationId, level: 'FATAL', module: 'panic', event: 'panic', code: 'RUST_PANIC',
        file: 'src-rust/server/metadata/browser/command.rs', line: 75, cause: input, fields: { input },
      } })
    },
  })
  const start = () => invoke(event, 'start', snapshot)
  // 无会话写者时仍交回助手的编号，以免页面失去唯一的故障线索。
  assert.deepEqual(await start(), { operationId: 'offline-helper-id' })
  const logs = []
  attachDiagnostics(contents, { native: entry => logs.push(entry), electron: entry => logs.push(entry) })
  const failed = await start()
  assert.ok(failed.operationId)
  assert.deepEqual(failed, { operationId: logs[0].operationId })
  assert.deepEqual(await start(), failed)
  assert.equal(logs.length, 1)
  assert.equal(logs[0].level, 'FATAL')
  assert.equal(logs[0].line, 75)
  const evidence = JSON.stringify(logs)
  assert.doesNotMatch(evidence, /private-browser-record/)
  // 业务库异常不能误触发档案隔离；换文档后仅本来源的确切问题触发重启。
  result = { mode: 'recovery' }
  assert.deepEqual(await start(), { mode: 'normal', needsAttention: true })
  assert.equal(recovery, 0)
  contents.emit('did-start-navigation', {}, page, false, true)
  result = { mode: 'recovery', profileNeedsRecovery: true }
  assert.deepEqual(await start(), { mode: 'recovery' })
  assert.equal(recovery, 1)
  assert.deepEqual(logs.map(entry => entry.level), ['FATAL', 'INFO'])
})
