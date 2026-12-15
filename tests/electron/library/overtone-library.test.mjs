import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { computed, effectScope, onScopeDispose, ref, shallowRef, watch } from 'vue'

// 与命令预览测试共用 Vue 的监听语义。这里只替换依赖 DOM 和样式的通知组件。
const hook = registerHooks({ resolve(name, context, next) {
  if (name === '@/features/feedback/notifications') {
    return { url: 'data:text/javascript,export const showNotification = (...args) => window.notice(...args)', shortCircuit: true }
  }
  return next(name.startsWith('@/') ? new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href : name, context)
} })
const { useOvertoneLibrary } = await import('../../../src/composables/mods/useOvertoneLibrary.ts')
hook.deregister()

// 两次读取保留相同的游戏和任务号，只能依赖请求次序与修订号区分。
const target = { gameId: 'wwmi', taskId: '11', mode: 'native-fixture' }
const first = { revision: 'a'.repeat(64), entries: [], presets: [] }
const second = { ...first, revision: 'b'.repeat(64) }
const rejected = { error: 'stale', operationId: 'abc-42-de' }

function library(t, replies) {
  const current = ref(target)
  const scope = effectScope()
  // 允许每一步独立提供挂起、取消、成功和失败回执。
  const request = t.mock.fn(async () => replies.shift())
  const open = t.mock.fn(async () => rejected)
  const browser = new EventTarget()
  browser.ssmt4Desktop = { modManagement: { mods: request, openModAssets: open } }
  browser.notice = t.mock.fn()
  // 模拟 Nuxt 注入和挂载，销毁时检查已解绑真实的 focus 监听。
  const imports = { ref, shallowRef, computed, watch, onScopeDispose, onMounted: cb => cb(), window: browser, useUiText: () => key => key }
  Object.assign(globalThis, imports)
  t.after(() => {
    scope.stop()
    for (const key of Object.keys(imports)) delete globalThis[key]
  })
  const state = scope.run(() => useOvertoneLibrary(computed(() => current.value)))
  return { current, state, request, open, browser, scope }
}

test('返回相同游戏时丢弃前一次的回执，不结束新请求或展示旧错误', async t => {
  const late = Promise.withResolvers()
  const latest = Promise.withResolvers()
  const { current, state, request, browser, scope } = library(t, [late.promise, latest.promise, second])
  current.value = undefined
  assert.equal(await state.refresh(), false)
  current.value = target
  // 旧任务拒绝时，页面仍应等待本次的读取。
  late.reject(new Error('old game'))
  await setImmediate()
  assert.equal(state.busy.value, true)
  assert.equal(state.error.value, '')
  assert.equal(state.view.value, undefined)
  // 窗口回到前台时已有请求就合并，空闲时才同步游戏中的更新。
  browser.dispatchEvent(new Event('focus'))
  latest.resolve(first)
  await setImmediate()
  assert.equal(state.view.value, first)
  browser.dispatchEvent(new Event('focus'))
  await setImmediate()
  assert.equal(state.view.value, second)
  // 页面销毁后聚焦窗口不能触发第四次查询。
  scope.stop()
  browser.dispatchEvent(new Event('focus'))
  assert.equal(request.mock.callCount(), 3)
})

test('取消导入保留原列表，提交失败后须重新读取才能应用搭配', async t => {
  const { state, request } = library(t, [first, null, rejected, second, first])
  await setImmediate()
  assert.equal(await state.change({ kind: 'import-archive' }), false)
  assert.equal(state.view.value, first)
  assert.deepEqual(request.mock.calls[1].arguments, ['wwmi', '11', { kind: 'import-archive' }, target.mode])
  // 失败必须清除旧快照，刷新后改为提交新版本。
  const apply = { kind: 'apply', name: 'Night' }
  assert.equal(await state.change(apply), false)
  assert.match(state.error.value, /mods.overtone.changeFailed.*abc-42-de/)
  assert.equal(await state.change(apply), false)
  assert.equal(await state.refresh(), true)
  assert.equal(state.error.value, '')
  assert.equal(await state.change(apply), true)
  assert.deepEqual(request.mock.calls[4].arguments, ['wwmi', '11', { ...apply, revision: second.revision }, target.mode])
})

test('单项封面和原生目录按当前任务读取，目录错误保留原诊断号', async t => {
  const { state, open, browser, request } = library(t, [first, { image: 'preview' }, rejected])
  await setImmediate()
  assert.equal(await state.cover('coat'), 'preview')
  assert.deepEqual(request.mock.calls[1].arguments, ['wwmi', '11', { kind: 'cover', id: 'coat' }, target.mode])
  await assert.rejects(state.cover('coat'), rejected)
  // 打开目录独立于列表动作，不应清空已有快照。
  await state.open()
  assert.deepEqual(open.mock.calls[0].arguments, ['wwmi', '11', target.mode])
  assert.match(browser.notice.mock.calls[0].arguments[2], /abc-42-de/)
  assert.equal(state.view.value, first)
})
