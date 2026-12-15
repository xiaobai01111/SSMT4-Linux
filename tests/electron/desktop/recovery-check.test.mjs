import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { createRenderer, effectScope, h, nextTick, ref } from 'vue'
import { publicReply } from '../../../electron/ipc/recovery/metadata-protocol.mjs'
import { withStartupNotices } from '../../../src/shared/metadataStatus.ts'

// 加载真实 Vue 组合函数和诊断记录器，只有 Nuxt 别名需要在 Node 中补齐。
const hooks = registerHooks({ resolve(name, context, next) {
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
const { provideRecoveryCheck, useRecoveryCheck } = await import('../../../src/composables/settings/useRecoveryCheck.ts')
hooks.deregister()

// 资源锁是普通模式里的临时状态，手动复查成功后换回无锁回执。
const normal = { mode: 'normal', items: [], pending: false }
const resource = { state: 'runtime-pending', reason: 'dataRecovery.reason.resourceBusy' }
const stale = { ...normal, resourcePending: true, items: [resource] }
const success = { value: normal }

function screen(t, bridge) {
  // 启动核验和设置页分别记录结果，避免误把其中一路的通知当成两路均已收到。
  const startup = { pending: ref(false), starting: ref(false), onResult: t.mock.fn() }
  const logs = []
  t.mock.timers.enable({ apis: ['setTimeout'] })
  // 只有时钟和日志收件人是替身，异常转换及编号分配仍走正式逻辑。
  globalThis.window = {
    setTimeout: (...args) => setTimeout(...args), clearTimeout: timer => clearTimeout(timer),
    ssmt4Logging: { write: async message => logs.push(message) },
  }
  // 无需 DOM。真实父子组件分别提供和读取窗口级状态，退出会释放监听与计时器。
  const renderer = createRenderer({ createComment: () => ({}), insert() {}, remove() {} })
  let state
  const page = { setup() {
    state = useRecoveryCheck()
    return () => null
  } }
  const app = renderer.createApp({ setup() {
    provideRecoveryCheck(bridge, startup)
    return () => h(page)
  } })
  // 组件只渲染占位注释，真正要断言的是窗口内注入的检查实例。
  app.mount({})
  t.after(() => {
    app.unmount()
    delete globalThis.window
  })
  // 等待 Vue 监听先更新，再手动推进复查时间，最后等待微任务里已经交付的回执。
  const advance = async ms => {
    await nextTick()
    t.mock.timers.tick(ms)
    await setImmediate()
  }
  return { state, startup, advance, logs }
}

function observe(t, state) {
  // 手动进入和离开设置页面，窗口仍然持有正在执行的检查。
  const scope = effectScope()
  // 页面初次挂载尚未读到报告，不能将其当成宿主已撤销复查。
  const pending = ref(), blocked = ref(false), onResult = t.mock.fn()
  scope.run(() => state.observe({ pending: () => pending.value, blocked: () => blocked.value, onResult }))
  t.after(() => scope.stop())
  return { pending, blocked, onResult, leave: () => scope.stop() }
}

test('桥只传递布尔复查标记，窗口启动提示不替换宿主模式或原始项目', () => {
  const profileIssue = 'dataRecovery.reason.profileInUse'
  const report = publicReply('status', { ...stale, private: true })
  const value = withStartupNotices(report, { profileIssue })
  assert.deepEqual(report, stale)
  assert.deepEqual(value.items, [resource])
  assert.equal(value.mode, 'normal')
  assert.equal(value.resourcePending, true)
  assert.equal(value.startupNotices[0].reason, profileIssue)
  assert.deepEqual(value.startupNotices[0].actions, [])
  // 宿主未授权时不得从相同的锁等待条目恢复定时器，也不接受伪造的字符串。
  const stopped = publicReply('check', { ...stale, resourcePending: false })
  assert.equal(withStartupNotices(stopped, { profileIssue }).resourcePending, false)
  assert.throws(() => publicReply('status', { ...stale, resourcePending: 'true' }), /复查标记/)
})

test('页面读到新的待办后停止启动复查，离页也不恢复旧定时器', async t => {
  const check = t.mock.fn()
  const { state, startup, advance } = screen(t, { check })
  startup.pending.value = true
  const page = observe(t, state)
  page.pending.value = true
  await advance(500)
  page.pending.value = false
  await advance(500)
  page.leave()
  await advance(2000)
  assert.equal(check.mock.callCount(), 0)
  assert.equal(startup.pending.value, false)
})

test('停止回执不会提前解锁，取消后保留原报告，成功复查再解除未核验标记', async t => {
  const checking = Promise.withResolvers(), stopping = Promise.withResolvers()
  const bridge = { check: t.mock.fn(() => checking.promise), cancelCheck: t.mock.fn(() => stopping.promise) }
  const { state, startup } = screen(t, bridge)
  const page = observe(t, state)
  assert.equal(await state.cancelCheck(), undefined)
  state.check(stale)
  // 第二次检查携带另一份快照，确保忙碌状态下没有偷偷替换上次报告。
  state.check(normal)
  assert.equal(state.retained.value.report, stale)
  assert.equal(state.manualChecking.value, true)
  const stop = state.cancelCheck()
  assert.equal(state.cancelState.value, 'requesting')
  await state.cancelCheck()
  await setImmediate()
  // 重复点击停止只能向本次检查发出一次请求。
  assert.equal(bridge.check.mock.callCount(), 1)
  const [id] = bridge.check.mock.calls[0].arguments
  assert.match(id, /^[a-f0-9-]{36}$/)
  assert.deepEqual(bridge.cancelCheck.mock.calls.map(call => call.arguments), [[id]])
  stopping.resolve({ value: { requested: true } })
  await stop
  assert.equal(state.cancelState.value, 'requested')
  assert.equal(state.checking.value, true)
  // 只有正式取消终态会转为页面的 cancelled 通知。
  checking.resolve({ error: 'cancel', errorCode: 'METADATA_CHECK_CANCELLED' })
  await setImmediate()
  assert.deepEqual(page.onResult.mock.calls[0].arguments, ['cancelled', false])
  assert.deepEqual(state.unverified.value, { report: stale, cancelled: true })
  assert.equal(state.retained.value, state.unverified.value)
  assert.equal(state.cancelState.value, undefined)
  assert.equal(state.checking.value, false)
  assert.equal(startup.onResult.mock.callCount(), 0)
  // 新申请拥有新令牌，成功后同时关闭启动时残留的提醒。
  bridge.check.mock.mockImplementation(async () => success)
  state.check(stale)
  await setImmediate()
  assert.notEqual(bridge.check.mock.calls[1].arguments[0], id)
  assert.equal(state.retained.value, undefined)
  assert.deepEqual(page.onResult.mock.calls[1].arguments, [success, false])
  assert.deepEqual(startup.onResult.mock.calls[0].arguments, [success, true])
})

test('离页后手动结果交给新页面，旧的停止请求不能污染另一轮检查', async t => {
  const old = Promise.withResolvers(), next = Promise.withResolvers(), delayed = Promise.withResolvers()
  const bridge = { check: t.mock.fn(() => old.promise), cancelCheck: t.mock.fn(() => delayed.promise) }
  const { state } = screen(t, bridge)
  const previous = observe(t, state)
  state.check(stale)
  const stop = state.cancelCheck()
  // 检查属于窗口，观察者可以在其完成前被替换。
  previous.leave()
  const current = observe(t, state)
  old.resolve(success)
  await setImmediate()
  assert.equal(previous.onResult.mock.callCount(), 0)
  assert.deepEqual(current.onResult.mock.calls[0].arguments, [success, false])
  // 第二轮已经开始时才收到第一轮的停止确认。
  bridge.check.mock.mockImplementation(() => next.promise)
  state.check(normal)
  delayed.resolve({ value: { requested: true } })
  await stop
  assert.equal(state.cancelState.value, undefined)
  bridge.cancelCheck.mock.mockImplementation(async () => ({ value: { requested: false } }))
  await state.cancelCheck()
  assert.equal(state.cancelState.value, 'unavailable')
  assert.equal(state.checking.value, true)
  // 空回执代表本次未能确认，和主动取消需要不同的页面提示。
  next.resolve(null)
  await setImmediate()
  assert.deepEqual(state.unverified.value, { report: normal, cancelled: false })
  assert.equal(state.cancelState.value, undefined)
})

test('启动与页面共用自动复查，确认框阻止更新，回执不会传给后来进入的页面', async t => {
  const delayed = Promise.withResolvers()
  const check = t.mock.fn(() => delayed.promise)
  const { state, startup, advance } = screen(t, { check })
  const previous = observe(t, state)
  startup.starting.value = true
  startup.pending.value = true
  previous.pending.value = true
  state.check(stale)
  await advance(2000)
  assert.equal(check.mock.callCount(), 0)
  startup.starting.value = false
  // 在复查期限前一毫秒阻止自动请求，解除阻止后重新等待完整周期。
  await advance(999)
  previous.blocked.value = true
  await advance(1000)
  assert.equal(check.mock.callCount(), 0)
  previous.blocked.value = false
  await advance(1000)
  // 定时复查没有手动取消令牌，也不提供保留报告。
  assert.deepEqual(check.mock.calls.map(call => call.arguments), [[]])
  assert.equal(state.checking.value, true)
  assert.equal(state.manualChecking.value, false)
  assert.equal(state.retained.value, undefined)
  previous.leave()
  const current = observe(t, state)
  // 为新页面移除启动阶段等待项，下一轮应完全由页面需求触发。
  startup.pending.value = false
  delayed.resolve(success)
  await setImmediate()
  assert.equal(current.onResult.mock.callCount(), 0)
  assert.equal(previous.onResult.mock.callCount(), 0)
  assert.deepEqual(startup.onResult.mock.calls[0].arguments, [success, false])
  // 当前页面自主发起的自动校验失败后不循环提交。
  check.mock.mockImplementation(async () => null)
  current.pending.value = true
  await advance(1000)
  assert.deepEqual(current.onResult.mock.calls[0].arguments, [null, true])
  await advance(5000)
  assert.equal(check.mock.callCount(), 2)
})

test('校验与取消 IPC 断开各自保留诊断编号，不清空上次报告', async t => {
  const active = Promise.withResolvers()
  const bridge = { check: () => active.promise, cancelCheck: async () => { throw new Error('closed cancel pipe') } }
  const { state, startup, logs } = screen(t, bridge)
  const page = observe(t, state)
  startup.pending.value = true
  state.check(stale)
  const failure = await state.cancelCheck()
  assert.equal(state.cancelState.value, undefined)
  assert.match(failure.operationId, /^[a-f0-9-]{36}$/)
  assert.equal(failure.error, 'dataRecovery.error.cancelCheck [诊断 ' + failure.operationId + ']')
  // 取消失败时主任务仍然在途。主任务断开后没有可信的新报告。
  assert.equal(state.manualChecking.value, true)
  active.reject(new Error('closed check pipe'))
  await setImmediate()
  const [reply, automatic] = page.onResult.mock.calls[0].arguments
  assert.equal(automatic, false)
  assert.equal(reply.error, 'dataRecovery.error.check [诊断 ' + reply.operationId + ']')
  assert.notEqual(reply.operationId, failure.operationId)
  // 两条提示都能通过各自的编号定位原始错误，不能复用另一次断连的编号。
  assert.deepEqual(logs.map(entry => entry.operationId), [failure.operationId, reply.operationId])
  assert.deepEqual(startup.onResult.mock.calls[0].arguments, [reply, true])
  assert.deepEqual(state.unverified.value, { report: stale, cancelled: false })
})
