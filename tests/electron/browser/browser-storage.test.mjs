import { gameRuntimeDefaults as runtime } from '../../../src/shared/runtimeDeclarations.ts'
import assert from 'node:assert/strict'
import { setImmediate as later } from 'node:timers/promises'
import { test } from 'node:test'
import { runInNewContext } from 'node:vm'
import { IDBFactory } from 'fake-indexeddb'
import { accessBookmarks } from '../../../src/features/storage/bookmarks.ts'
import { BrowserSaveUnprotected, browserRecords, checkBrowserStorage, desktopModPreferences, writeDraftStorage } from '../../../src/features/storage/browser.ts'
import { parseProfile, profileDefaults } from '../../../src/features/games/profile.ts'
import { modPreferenceDefaults } from '../../../src/features/mods/model.ts'
import { browserStorageSource } from '../../../src/shared/browserStorage/records.ts'
import { webAddress } from '../../../src/shared/webAddress.ts'

const one = { id: 3, name: 'One', url: 'https://one.example/' }
const two = { id: 7, name: 'Two', url: 'https://two.example/' }
const empty = { records: {}, unreadable: [], credentials: [] }
const draftKey = 'ssmt4.game-settings.v1:game:my-game'
const modKey = 'ssmt4.mod-preferences.v1'

// 独立模拟旧档案，使每个用例都能检查迁移前的原件是否保持不变。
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
  await assert.rejects(desktopModPreferences(), denied)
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

// 成功、明确拒绝和保存后确认失败均应消费宿主回执，遗留浏览器数据始终不动。
test('桌面书签把修改意图交给宿主，保存失败或确认丢失均不转写旧 IndexedDB', async t => {
  const replies = [null, { value: [one], unprotected: true }, { value: [one] }]
  const { idb, calls } = renderer(t, async () => replies.shift())
  await checkBrowserStorage('start')
  const edit = { next: { name: one.name, url: one.url } }
  await assert.rejects(accessBookmarks(edit))
  await assert.rejects(accessBookmarks(edit), BrowserSaveUnprotected)
  assert.deepEqual(await accessBookmarks(), [one])
  assert.deepEqual(calls.slice(1), [edit, edit, null].map(change => ['data', { role: 'bookmarks', edit: change }]))
  assert.deepEqual(await idb.databases(), [])
})

test('桌面书签对重复地址和过期表单显示后端的拒绝原因', async t => {
  const { idb } = renderer(t, async (_, value) => ({ rejected: value.edit.previous ? 'changed' : 'duplicate' }))
  await checkBrowserStorage('start')
  await assert.rejects(accessBookmarks({ next: one }), { message: 'websites.validation.duplicate', field: 'url' })
  await assert.rejects(accessBookmarks({ previous: one }), { message: 'websites.validation.changed' })
  assert.deepEqual(await idb.databases(), [])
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

test('宿主拒绝更新 Mod 偏好时不回写旧值，不采纳损坏的原记录', async t => {
  const { local, calls } = renderer(t, async () => ({ rejected: 'changed' }))
  await checkBrowserStorage('start')
  const prefs = { ...modPreferenceDefaults(), localSort: 'name' }
  const edit = { expected: modPreferenceDefaults(), patch: { localSort: 'name' } }
  await assert.rejects(desktopModPreferences(edit))
  assert.deepEqual(calls[1], ['data', { role: 'mod-preferences', edit }])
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

for (const selected of ['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12']) {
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
    for (const migotoMode of ['efmi-vulkan', 'wwmi-dx12-rt', 'custom', 'constructor', '']) {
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

test('启动核验期间提交的收藏等待同一档案的正常回执', async t => {
  const { calls } = renderer(t, async () => ({ value: [one] }))
  const startup = checkBrowserStorage('start')
  const saved = accessBookmarks({ next: one })
  // 快速交互不得抢先写入，也无需用户在核验结束后重新提交。
  await startup
  assert.equal((await saved)[0].name, one.name)
  assert.deepEqual(calls.map(([action]) => action), ['start', 'data'])
})

test('启动回执要求恢复时，队列中的收藏不创建数据库', async t => {
  const { idb } = renderer(t)
  window.ssmt4BrowserStorage.request = async () => ({ mode: 'recovery' })
  const startup = checkBrowserStorage('start')
  const rejected = assert.rejects(accessBookmarks({ next: one }), { message: 'BROWSER_STORAGE_WRITE_UNAVAILABLE' })
  await Promise.all([startup, rejected])
  assert.deepEqual(await idb.databases(), [])
})

// 关窗必须等待最后一次保存的结果，防止把旧观测当作本轮最终状态。
test('close blocks new writes and attests after an in-flight native save', async t => {
  // 挂起原生保存，并在同一时刻要求封存与发起另一轮写入。
  let finish
  const { calls, notify } = renderer(t, async () => new Promise(resolve => { finish = resolve }))
  await checkBrowserStorage('start')
  const pending = desktopModPreferences({ expected: modPreferenceDefaults(), reset: true })
  await later()
  assert.equal(calls.at(-1)[0], 'data')
  notify('close')
  await assert.rejects(desktopModPreferences({ expected: modPreferenceDefaults(), reset: true }), { message: 'BROWSER_STORAGE_WRITE_UNAVAILABLE' })
  assert.equal(calls.at(-1)[0], 'data')
  // 已准备的保存允许收尾；新写入被拒绝后才能取最终快照。
  finish({ value: modPreferenceDefaults() })
  await pending
  await later()
  assert.equal(calls.at(-1)[0], 'close')
})
