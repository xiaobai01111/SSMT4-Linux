import assert from 'node:assert/strict'
import { parse } from 'smol-toml'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { computed, effectScope, nextTick, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { profileKey } from '../../../src/features/games/profile.ts'

// 与启动页面测试一样，仅补上 Nuxt 客户端标记、路径别名和通知出口。
const source = new URL('../../../src/composables/games/useGameProfile.ts', import.meta.url).href
const hooks = registerHooks({
  resolve(name, context, next) {
    if (name === '@/features/feedback/notifications') {
      const port = 'export const showNotification = (...args) => window.notices.push(args)'
      return { url: 'data:text/javascript,' + encodeURIComponent(port), shortCircuit: true }
    }
    return next(name.startsWith('@/') ? new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href : name, context)
  },
  load(url, context, next) {
    const result = next(url, context)
    return url === source ? { ...result, source: result.source + '\nimport.meta.client = true' } : result
  },
})
const { useGameProfile } = await import(source)
const { useGameRulesPreview } = await import('../../../src/composables/games/useGameRulesPreview.ts')
const { useMigotoCheck } = await import('../../../src/composables/games/useMigotoCheck.ts')
const { gameMaintenanceSample } = await import('../../../src/features/games/maintenance.ts')
hooks.deregister()

const game = { id: 'sample', name: '示例游戏' }
const operationId = '12345678-1234-4321-abcd-0123456789ab'
const failure = errorCode => ({ error: '宿主拒绝', errorCode, operationId })
const accepted = value => ({ value })
const desktop = executable => accepted({ launch: { executable } })
const calls = fn => fn.mock.calls.map(call => call.arguments)

function globals(t, imports) {
  // Node 可能自带只读 navigator 或 localStorage，按属性描述符恢复原有环境。
  for (const [name, value] of Object.entries(imports)) {
    const saved = Object.getOwnPropertyDescriptor(globalThis, name)
    Object.defineProperty(globalThis, name, { configurable: true, value })
    t.after(() => {
      if (saved) Object.defineProperty(globalThis, name, saved)
      else delete globalThis[name]
    })
  }
}

function page(t, bridge = {}) {
  const scope = effectScope(), notices = [], logs = [], receipts = [], published = []
  const local = new Map()
  const localStorage = { getItem: key => local.get(key) ?? null, setItem: (key, value) => local.set(key, value) }
  const browser = { ssmt4Desktop: bridge, ssmt4Logging: { write: async entry => logs.push(entry) }, localStorage, notices }
  let feedback
  // 真正的 Vue 依赖追踪和作用域销毁驱动异步状态，宿主由每个用例控制回执先后。
  globals(t, {
    computed, ref, shallowRef, watch, onScopeDispose, window: browser, localStorage,
    useUiText: () => key => key,
    useFeedbackNotice: read => { feedback = read },
    useSavedGameInfo: () => ({ publish: (...args) => published.push(args) }),
  })
  t.after(() => scope.stop())
  const profile = () => scope.run(() => useGameProfile(game, (...args) => receipts.push(args)))
  return { scope, notices, logs, receipts, published, local, profile, feedback: () => feedback?.() }
}

test('保存冻结一次提交的配置和展示名称，交付期间继续编辑仍是未保存草稿', async t => {
  // 首次读取和保存分别等待独立回执，便于验证请求去重。
  const first = Promise.withResolvers(), completion = Promise.withResolvers()
  const read = t.mock.fn(() => first.promise), save = t.mock.fn(() => completion.promise)
  const view = page(t, { gameProfiles: { read, save } })
  const editor = view.profile()
  assert.equal(editor.loading.value, true)
  await editor.load()
  await editor.save()
  assert.deepEqual(calls(read), [[game.id]])
  assert.deepEqual(calls(save), [])
  first.resolve(desktop('/old'))
  await setImmediate()
  assert.equal(editor.synchronized.value, true)
  await editor.save()
  assert.deepEqual(calls(save), [])
  editor.draft.value.info.displayName = '第一次提交'
  editor.draft.value.launch.args = '--flag'
  const pending = editor.save()
  assert.equal(editor.saving.value, true)
  editor.draft.value.info.displayName = '继续编辑'
  await editor.save()
  // 只发一笔保存，宿主确认前不向游戏库发布任何展示字段。
  assert.equal(save.mock.callCount(), 1)
  const [[id, payload]] = calls(save)
  assert.equal(id, game.id)
  const { expected, draft: submitted, replace } = JSON.parse(payload)
  assert.deepEqual(expected, { launch: { executable: '/old' } })
  assert.deepEqual(replace, [])
  assert.equal(submitted.info.displayName, '第一次提交')
  assert.deepEqual(view.published, [])
  // 完成时发布提交瞬间的名称，同时同步其他窗口更新的开关和模式。
  const persisted = { ...submitted, launch: { ...submitted.launch, migotoEnabled: true, migotoMode: 'dx12' }, future: 42 }
  completion.resolve(accepted({ profile: persisted, conflict: false }))
  await pending
  assert.equal(editor.saving.value, false)
  assert.equal(view.published[0][1].displayName, '第一次提交')
  assert.equal(editor.draft.value.info.displayName, '继续编辑')
  assert.equal(editor.draft.value.launch.migotoEnabled, true)
  assert.equal(editor.draft.value.launch.migotoMode, 'dx12')
  assert.equal(editor.synchronized.value, false)
  // 手动恢复原值即可同步，无须第二次保存。
  editor.draft.value.info.displayName = '第一次提交'
  assert.equal(editor.synchronized.value, true)
  // 重置单组保留其他编辑，整份重置则恢复默认启动参数。
  editor.reset('info')
  assert.equal(editor.draft.value.launch.args, '--flag')
  editor.reset()
  assert.equal(editor.draft.value.launch.args, '')
  assert.deepEqual(view.receipts, [['game.profile.saved'], ['game.profile.reset', 'info'], ['game.profile.reset', 'info']])
})

test('入口更正后回读失败只重试入口，不覆盖等待中的其他编辑', async t => {
  // 首次加载正常，入口登记已成功，紧接着的读回发生临时故障。
  const replies = [desktop('/old'), failure('READ_FAILED'), desktop('/new'), desktop('/published')]
  const read = t.mock.fn(async () => replies.shift())
  const view = page(t, { gameProfiles: { read } })
  const editor = view.profile()
  await setImmediate()
  editor.draft.value.launch.args = '--edited'
  const entry = Promise.withResolvers()
  const binding = editor.bindEntry(() => entry.promise)
  assert.equal(editor.saveBlocked.value, true)
  entry.resolve()
  await binding
  assert.equal(editor.loadFailed.value, true)
  assert.match(editor.readNotice.value.text, /game.profile.desktopReadFailed/)
  assert.ok(editor.readNotice.value.text.includes(operationId))
  await editor.load()
  assert.equal(editor.loadFailed.value, false)
  assert.equal(editor.readNotice.value, undefined)
  // 重试后仅同步登记的新主程序，启动参数仍用玩家草稿。
  assert.equal(editor.draft.value.launch.executable, '/new')
  assert.equal(editor.draft.value.launch.args, '--edited')
  // 已经发布但未确认持久化时仍读回新基线，并向调用方保留原告警。
  const issue = failure('CONFIG_PUBLISHED_UNSYNCED')
  await assert.rejects(editor.bindEntry(async () => { throw issue }), error => error === issue)
  assert.equal(editor.draft.value.launch.executable, '/published')
  assert.equal(editor.synchronized.value, false)
  assert.equal(read.mock.callCount(), 4)
})

test('部分清理失败时锁住保存直到重新核实，不能把宿主读回的开关覆盖到草稿', async t => {
  // 按顺序模拟初次读取、清理后的读取失败及玩家按下重试后的结果。
  const reports = [desktop('/current'), failure('READ_FAILED'), accepted({ launch: { migotoEnabled: true } })]
  const failures = ['MIGOTO_CLEANUP_PARTIAL', 'MIGOTO_DEPLOYMENT_KEPT', 'CONFIG_READ_ONLY', 'METADATA_SAVE_UNPROTECTED']
  const save = t.mock.fn(async () => failure(failures.shift()))
  const view = page(t, { gameProfiles: { read: async () => reports.shift(), save } })
  const editor = view.profile()
  await setImmediate()
  editor.draft.value.launch.executable = '/draft'
  assert.equal(view.feedback(), undefined)
  await editor.save()
  // 未知清理结果不得再次写盘。
  assert.equal(editor.saveBlocked.value, true)
  assert.match(view.feedback().text, /migoto.cleanup.statusUnavailable/)
  await editor.save()
  assert.equal(save.mock.callCount(), 1)
  // 回读更新基线，重新打开编辑器的保存入口，显式提醒盘上的实际开关。
  const retry = view.feedback().action
  assert.equal(retry.disabled(), false)
  await retry.run()
  assert.equal(editor.saveBlocked.value, false)
  assert.equal(editor.draft.value.launch.migotoEnabled, false)
  assert.equal(editor.draft.value.launch.executable, '/draft')
  assert.match(view.feedback().text, /migoto.cleanup.profileEnabled/)
  await editor.save()
  // 宿主保留部署时没有部分写入，界面不提供刷新入口。
  assert.match(view.feedback().text, /migoto.cleanup.kept/)
  assert.equal(view.feedback().action, undefined)
  await editor.save()
  assert.match(view.notices.at(-1)[2], /configSave.readOnly/)
  assert.equal(editor.synchronized.value, false)
  // 发布成功但未保护的回执更新基线，同时保留警告和原诊断号。
  reports.push(desktop('/draft'))
  await editor.save()
  assert.equal(editor.synchronized.value, true)
  assert.deepEqual(view.notices.at(-1), ['warning', game.name, 'configSave.unprotected [诊断 ' + operationId + ']'])
})

test('首次读失败不允许覆盖，旧浏览器配置只作为草稿导入', async t => {
  const reads = [failure('READ_FAILED'), accepted(null)]
  const save = t.mock.fn(async () => null)
  const view = page(t, { gameProfiles: { read: async () => reads.shift(), save } })
  // 模拟同 ID 的旧配置，其中启动脚本必须由用户重新确认。
  const legacy = JSON.stringify({ launch: { preScript: 'legacy' } })
  view.local.set(profileKey(game.id), legacy)
  const editor = view.profile()
  await setImmediate()
  assert.equal(editor.loadFailed.value, true)
  await editor.save()
  assert.equal(save.mock.callCount(), 0)
  await editor.load()
  assert.equal(editor.draft.value.launch.preScript, 'legacy')
  assert.equal(editor.synchronized.value, false)
  assert.deepEqual(editor.readNotice.value, { tone: 'info', text: 'game.profile.legacyLoaded' })
  // 空回执不能让草稿变成已保存配置。
  await editor.save()
  const { expected } = JSON.parse(calls(save)[0][1])
  assert.equal(expected, null)
  assert.match(view.notices[0][2], /game.profile.desktopSaveFailed/)
  assert.equal(editor.synchronized.value, false)
})

test('浏览器预览从本地读取并导出当前草稿，错误导入保持原值', async t => {
  const view = page(t)
  const editor = view.profile()
  const text = JSON.stringify({ info: { configName: 'custom/title' }, launch: { env: [{ key: 'A', value: 'B' }] } })
  await editor.importFile(new File([text], 'import.json'))
  // 错误文件即使包含一个合法组名也不能部分写入。
  await editor.importFile(new File(['{"launch":false}'], 'invalid.json'))
  assert.equal(editor.draft.value.info.configName, 'custom/title')
  assert.match(view.notices[0][2], /game.profile.importFailed/)
  await editor.save()
  const persisted = JSON.parse(view.local.get(profileKey(game.id)))
  assert.deepEqual(persisted.launch.env, [{ key: 'A', value: 'B' }])
  assert.equal(editor.synchronized.value, true)
  // 复制和下载都取未保存草稿，不能修改存储键或附加外部文件。
  editor.draft.value.launch.args = '--new'
  const writeText = t.mock.fn(async () => {})
  const link = { click: t.mock.fn() }
  globals(t, { navigator: { clipboard: { writeText } }, document: { createElement: () => link } })
  await editor.copy()
  const [[copy]] = calls(writeText)
  const copied = parse(copy)
  assert.equal(copied.launch.args, '--new')
  t.mock.timers.enable({ apis: ['setTimeout'] })
  // 浏览器在点击后才接管下载，业务代码不能提前撤销地址。
  const revoke = t.mock.method(URL, 'revokeObjectURL')
  editor.download()
  assert.equal(link.download, 'custom_title.toml')
  assert.equal(link.click.mock.callCount(), 1)
  assert.equal(revoke.mock.callCount(), 0)
  t.mock.timers.tick(1000)
  assert.deepEqual(calls(revoke), [[link.href]])
  assert.equal(editor.synchronized.value, false)
})

test('规则预览只采纳当前游戏和安装代次，维护成功后刷新，故障可重试', async t => {
  const old = Promise.withResolvers(), current = Promise.withResolvers()
  const replies = [old.promise, current.promise, failure('RULE_FAILED'), accepted({ revision: 'restored' })]
  const previewRules = t.mock.fn(async () => replies.shift())
  const view = page(t, { downloads: { previewRules } })
  const selected = ref(game.id), job = ref('9007199254740993')
  // 共享采样会在其他维护用例中复用，退出时恢复原引用。
  const previous = gameMaintenanceSample.value
  const rules = view.scope.run(() => useGameRulesPreview(() => selected.value, () => job.value))
  t.after(() => { gameMaintenanceSample.value = previous })
  assert.equal(rules.reading.value, true)
  // 新安装与旧安装的编号不能通过 Number 比较，更不能由旧回执结束新请求。
  job.value = '9007199254740992'
  await nextTick()
  old.resolve(accepted({ revision: 'old' }))
  await setImmediate()
  assert.equal(rules.preview.value, null)
  assert.equal(rules.reading.value, true)
  current.resolve(accepted({ revision: 'current' }))
  await setImmediate()
  assert.equal(rules.preview.value.revision, 'current')
  // 以实际采样结构触发观察者，区分无关任务和当前任务的维护结果。
  const publish = async (action, phase, jobId = job.value) => {
    gameMaintenanceSample.value = { gameId: selected.value, result: { status: { maintenance: { action, phase, jobId } } } }
    await setImmediate()
  }
  await publish('restore', 'complete', 'old')
  await publish('apply', 'running')
  await publish('verify', 'complete')
  assert.deepEqual(calls(previewRules), [[game.id, '9007199254740993'], [game.id, '9007199254740992']])
  // 收到规则终态后撤下旧预览，错误编号可以用于诊断此次刷新。
  await publish('restore', 'complete')
  assert.equal(rules.preview.value, null)
  const retry = view.feedback()
  assert.ok(retry.text.includes(operationId))
  assert.equal(retry.action.disabled(), false)
  await retry.action.run()
  assert.equal(rules.preview.value.revision, 'restored')
  assert.equal(view.feedback(), undefined)
  selected.value = undefined
  await nextTick()
  assert.equal(rules.preview.value, null)
  assert.equal(previewRules.mock.callCount(), 4)
})

test('手动预检只接受最后一张回执，依赖发布后要求重查，离开不再回填', async t => {
  const first = Promise.withResolvers(), last = Promise.withResolvers()
  // 末尾请求挂起到离开页面后，验证销毁令牌生效。
  const reports = [first.promise, accepted({ ready: false }), failure('GAME_OR_PREFIX_BUSY'), last.promise]
  const loaderCheck = t.mock.fn(async () => reports.shift())
  const view = page(t, { gameProfiles: { loaderCheck } })
  const profile = { launch: { migotoEnabled: true } }
  const requested = shallowRef({ gameId: game.id, importer: {}, publication: 1, profile })
  const check = view.scope.run(() => useMigotoCheck(() => requested.value))
  assert.equal(check.available, true)
  assert.equal(loaderCheck.mock.callCount(), 0)
  const pending = check.check()
  assert.equal(check.pending.value, true)
  await check.check()
  first.resolve(accepted({ ready: true }))
  await pending
  // 旧成功不能覆盖新报告中的依赖未满足状态。
  assert.equal(check.result.value.ready, false)
  const payload = JSON.stringify(profile)
  assert.deepEqual(calls(loaderCheck)[0], [game.id, payload])
  // 即使启动参数相同，依赖发布代次变化也必须撤下旧报告。
  requested.value = { ...requested.value, publication: 2 }
  assert.equal(check.needsRecheck.value, true)
  assert.equal(check.result.value, undefined)
  await check.check()
  assert.equal(check.needsRecheck.value, false)
  assert.equal(check.failure.value, 'game.common.gameOrPrefixBusy [诊断 ' + operationId + ']')
  const running = check.check()
  view.scope.stop()
  last.resolve(accepted({ ready: true }))
  await running
  assert.equal(check.result.value, undefined)
})

test('自动预检随草稿改变再发起，移除目标立即作废在途结果', async t => {
  const late = Promise.withResolvers()
  const loaderCheck = t.mock.fn(async () => late.promise)
  const view = page(t, { gameProfiles: { loaderCheck } })
  const input = ref({ gameId: game.id, profile: { launch: { args: 'first' } }, importer: {} })
  const check = view.scope.run(() => useMigotoCheck(() => input.value, true))
  // 深层编辑不需要更换整个草稿对象。
  input.value.profile.launch.args = 'second'
  assert.equal(loaderCheck.mock.callCount(), 2)
  const second = JSON.parse(calls(loaderCheck)[1][1])
  assert.equal(second.launch.args, 'second')
  // 同时失效两次检查，后到的任何回执都不能重新打开确认入口。
  input.value = undefined
  late.resolve(accepted({ ready: true }))
  await setImmediate()
  assert.equal(check.pending.value, false)
  assert.equal(check.result.value, undefined)
  assert.equal(check.failure.value, '')
})
