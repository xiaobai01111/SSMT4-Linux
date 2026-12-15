import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { computed, effectScope, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { uiText } from '../../../src/shared/uiText.ts'

// Node 不运行 Nuxt 客户端构建，只补上客户端标记、别名与通知出口。
const source = new URL('../../../src/composables/games/useGameStart.ts', import.meta.url).href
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
    if (url !== source) return result
    // 客户端属性只在调用组合函数时读取，在模块末尾赋值可保留原始行号。
    return { ...result, source: result.source + '\nimport.meta.client = true' }
  },
})
const { useGameStart } = await import(source)
hooks.deregister()

const first = { id: 'first', name: '第一款游戏' }, second = { id: 'second', name: '第二款游戏' }
// 桌面端要求 32 位小写十六进制令牌，空闲回执没有令牌。
const token = '0123456789abcdef'.repeat(2)
const completed = { value: { completed: true } }
const status = phase => ({ value: phase === 'idle' ? { phase } : { phase, token } })
const calls = fn => fn.mock.calls.map(call => call.arguments)

function page(t, profiles) {
  // 每个页面独立保存 Nuxt 状态，一次选择变化不能重新创建请求列表。
  const scope = effectScope(), selected = shallowRef(first), editing = ref(false)
  const state = new Map(), notices = [], logs = []
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const browser = Object.assign(new EventTarget(), {
    notices, ssmt4Desktop: { gameProfiles: { read: async () => ({ value: {} }), ...profiles } },
    ssmt4Logging: { write: async entry => logs.push(entry) },
    setTimeout: (...args) => setTimeout(...args), clearTimeout: id => clearTimeout(id),
  })
  let feedback
  // 用作用域销毁模拟页面卸载，让生产代码自行撤销计时器和焦点监听。
  const imports = {
    computed, ref, shallowRef, watch, window: browser, onMounted: run => run(), onBeforeUnmount: onScopeDispose,
    useUiText: () => (key, params) => uiText('zh-CN', key, params),
    useFeedbackNotice: read => { feedback = read },
    useState(key, initial) {
      if (!state.has(key)) state.set(key, ref(initial()))
      return state.get(key)
    },
  }
  Object.assign(globalThis, imports)
  t.after(() => {
    scope.stop()
    for (const key of Object.keys(imports)) delete globalThis[key]
  })
  const launcher = scope.run(() => useGameStart(() => selected.value, () => editing.value))
  // 只推进轮询时钟，随后等待桌面回执对应的微任务全部交付。
  const advance = async (ms = 1000) => { t.mock.timers.tick(ms); await setImmediate() }
  const focus = () => browser.dispatchEvent(new Event('focus'))
  return { ...launcher, selected, editing, notices, logs, feedback, advance, focus, scope }
}

test('启动回执等待游戏退出，运行期只凭宿主会话令牌终止，收尾阶段禁止重复操作', async t => {
  // 启动和终止使用不同的 IPC 请求，宿主可先发布阶段再分别完成请求。
  const run = Promise.withResolvers(), stopping = Promise.withResolvers()
  const launch = t.mock.fn(() => run.promise), stop = t.mock.fn(() => stopping.promise)
  let host = 'idle'
  const session = t.mock.fn(async () => status(host))
  const view = page(t, { session, launch, stop })
  assert.equal(view.phase.value, 'checking')
  await setImmediate()
  assert.equal(view.phase.value, 'idle')
  const pending = view.start()
  // 宿主可能尚未发布起始阶段，第二次点击也不能重复提交。
  await setImmediate()
  assert.equal(view.phase.value, 'starting')
  await view.start()
  await view.stop()
  assert.deepEqual(calls(launch), [[first.id]])
  assert.deepEqual(calls(stop), [])
  // 启动 Promise 尚未完成时，运行态已允许发送一次终止。
  host = 'running'
  await view.advance()
  assert.equal(view.phase.value, 'running')
  const request = view.stop()
  await setImmediate()
  assert.equal(view.phase.value, 'stopping')
  await view.stop()
  // 后置脚本仍在执行时优先展示收尾阶段，不能因终止回执未到而退回停止中。
  host = 'finishing'
  await view.advance()
  assert.equal(view.phase.value, 'finishing')
  stopping.resolve(completed)
  await request
  await view.stop()
  assert.deepEqual(calls(stop), [[first.id, token]])
  // 正常退出也可能丢失部分日志，界面必须保留独立的采集告警。
  host = 'idle'
  run.resolve({ value: { completed: true, captureWarnings: [{ kind: 'collectorDropped', count: 3 }] } })
  await pending
  await setImmediate()
  assert.equal(view.phase.value, 'idle')
  assert.deepEqual(view.notices, [['warning', first.name, {
    text: '本次游戏运行日志可能不完整。 采集器丢弃了部分日志记录（已知 3 条）。', logKey: 'game.capture.warning',
  }]])
  // 两个请求均结算且宿主确认空闲后，不应再定时唤醒宿主。
  const reads = session.mock.callCount()
  await view.advance(5000)
  assert.equal(session.mock.callCount(), reads)
})

test('切换游戏和打开设置都撤销旧读取，重新聚焦时须等新令牌，卸载后停止轮询', async t => {
  const stale = Promise.withResolvers(), draft = Promise.withResolvers(), fresh = Promise.withResolvers()
  const replies = [stale.promise, status('idle'), fresh.promise]
  const session = t.mock.fn(async () => replies.shift())
  const read = t.mock.fn(async id => id === first.id ? draft.promise : { value: { launch: { executable: '/bin/game' } } })
  const stop = t.mock.fn(async () => completed)
  const view = page(t, { session, read, stop })
  view.editing.value = true
  view.selected.value = second
  await setImmediate()
  assert.equal(view.phase.value, 'idle')
  // 新页面已经收到空闲回执，此后旧页面的运行态和已保存路径都不能生效。
  stale.resolve(status('running'))
  draft.resolve({ value: { launch: { executable: '/old/game' } } })
  await setImmediate()
  assert.equal(view.configured.value, false)
  assert.equal(view.phase.value, 'idle')
  // 即使取消编辑，也要重新读当前游戏实际保存的可执行路径。
  view.editing.value = false
  await setImmediate()
  assert.deepEqual(calls(read), [[first.id], [second.id]])
  assert.equal(view.configured.value, true)
  // 空闲时其他窗口可能启动游戏，本页须在重新聚焦后复核。
  view.focus()
  assert.equal(view.phase.value, 'checking')
  await view.stop()
  assert.deepEqual(calls(stop), [])
  fresh.resolve(status('running'))
  await setImmediate()
  assert.equal(view.phase.value, 'running')
  // 仍有运行态轮询待执行，卸载后焦点事件和定时器均不得再请求宿主。
  view.scope.stop()
  view.focus()
  await view.advance()
  assert.deepEqual(calls(session), [[first.id], [second.id], [second.id]])
})

test('状态读取失败不能当作空闲，恢复后允许启动，晚到的启动器错误归属原游戏', async t => {
  const failure = { error: '服务不可用', operationId: 'abc-42-de' }
  const session = t.mock.fn(async () => status('idle'))
  session.mock.mockImplementationOnce(async () => failure)
  const job = Promise.withResolvers(), launchPublisher = t.mock.fn(() => job.promise)
  const view = page(t, { session, launchPublisher })
  await setImmediate()
  assert.equal(view.phase.value, 'unavailable')
  assert.deepEqual(view.feedback(), { type: 'error', title: first.name, text: '无法读取游戏运行状态。 [诊断 abc-42-de]' })
  // 超出安全整数范围的安装号在 IPC 往返中保持字符串。
  const jobId = '9007199254740993'
  await view.startPublisher(jobId)
  assert.deepEqual(calls(launchPublisher), [])
  await view.advance()
  assert.equal(view.phase.value, 'idle')
  assert.equal(view.feedback(), undefined)
  const pending = view.startPublisher(jobId)
  view.selected.value = second
  job.resolve({ ...failure, errorCode: 'GAME_OR_PREFIX_BUSY' })
  await pending
  assert.deepEqual(calls(launchPublisher), [[first.id, jobId]])
  assert.deepEqual(view.notices, [['error', first.name, '游戏或前缀正在使用，请稍后重试。 [诊断 abc-42-de]']])
  // 宿主已给出诊断编号，页面不应再生成第二条相同故障记录。
  assert.deepEqual(view.logs, [])
  assert.equal(view.phase.value, 'idle')
})

test('启动请求被拒后可重试，停止请求被拒后释放占位并保留发起操作时的游戏名', async t => {
  const failure = { error: '服务断开', operationId: 'abc-42-de' }
  const offline = new Error('IPC unavailable', { cause: failure })
  let host = 'idle'
  const session = async id => status(id === first.id ? host : 'idle')
  const launch = t.mock.fn(async () => { throw offline })
  const request = Promise.withResolvers(), stop = t.mock.fn(() => request.promise)
  const view = page(t, { session, read: async () => failure, launch, stop })
  await setImmediate()
  assert.equal(view.configured.value, false)
  assert.equal(view.publisherAvailable, false)
  // 旧版桥缺少发行商启动入口时，不得回退成普通启动。
  await view.startPublisher('123')
  assert.deepEqual(calls(launch), [])
  await view.start()
  await setImmediate()
  assert.equal(view.phase.value, 'idle')
  host = 'running'
  view.focus()
  await setImmediate()
  const pending = view.stop()
  view.selected.value = second
  request.reject(offline)
  await pending
  assert.equal(view.phase.value, 'idle')
  // 切回原游戏才能观察到终止请求的占位是否释放。
  view.selected.value = first
  await setImmediate()
  assert.equal(view.phase.value, 'running')
  assert.deepEqual(calls(stop), [[first.id, token]])
  assert.deepEqual(view.notices, [
    ['error', first.name, '无法启动游戏，请检查运行环境。 [诊断 abc-42-de]'],
    ['error', first.name, '无法终止游戏。 [诊断 abc-42-de]'],
  ])
})
