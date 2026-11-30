import assert from 'node:assert/strict'
import test from 'node:test'

function nuxtHooks() {
  const hooks = new Map()
  const register = (name, handler) => hooks.set(name, handler)
  // 插件只依赖 Nuxt 的注册表及 Vue 应用卸载钩子。
  const app = { hook: register, vueApp: { onUnmount: handler => register('unmount', handler) } }
  return { app, hooks }
}

test('Nuxt 只采集 Vue 和浏览器故障，不输出页面挂载调试日志', async t => {
  const sent = []
  const browser = new EventTarget()
  browser.ssmt4Logging = { async write(event) { sent.push(event) } }
  // Node 不运行 Nuxt 自动导入。测试用同一个客户端插件，仅替换注册入口和文档事件目标。
  globalThis.window = browser
  globalThis.defineNuxtPlugin = plugin => plugin
  t.after(() => {
    delete globalThis.window
    delete globalThis.defineNuxtPlugin
  })
  const { default: plugin } = await import('../../src/plugins/logging.client.ts')
  const { app, hooks } = nuxtHooks()
  const { provide } = plugin.setup(app)
  assert.deepEqual(Object.keys(provide.log), ['warning', 'error'])
  const vueError = hooks.get('vue:error')

  const componentError = new Error('示例 Vue 错误')
  vueError(componentError, null, 'mounted hook')
  // 模拟 Vue 转交给浏览器的同一异常，以及没有脚本诊断数据的资源错误。
  const bubbled = new ErrorEvent('error', { error: componentError, cancelable: true })
  assert.equal(browser.dispatchEvent(bubbled), false)
  const resource = new Event('error', { cancelable: true })
  assert.equal(browser.dispatchEvent(resource), true)

  const script = new ErrorEvent('error', {
    error: new Error('示例脚本错误'), filename: 'https://example.test/script.js', lineno: 21, cancelable: true,
  })
  assert.equal(browser.dispatchEvent(script), false)
  // Node 没有 PromiseRejectionEvent 构造函数，reason 仍与浏览器实际事件一致。
  const promise = Object.assign(new Event('unhandledrejection', { cancelable: true }), { reason: '示例拒绝' })
  assert.equal(browser.dispatchEvent(promise), false)

  assert.deepEqual(sent.map(event => event.event), ['vue_error', 'window_error', 'unhandled_rejection'])
  assert.ok(sent.every(event => event.level === 'ERROR'))
  assert.match(sent[0].message, /mounted hook/)
  assert.equal(sent[0].stack, componentError.stack)
  assert.equal(sent[1].file, script.filename)
  assert.equal(sent[1].line, 21)
  assert.equal(sent[2].cause, promise.reason)
  // 卸载后窗口事件与已销毁的 Vue 应用无关。
  const appError = hooks.get('app:error')
  appError(componentError)
  appError(new Error('初始化失败'))
  const stylesheet = new Event('error')
  // 资源错误没有 ErrorEvent 属性；地址作为原因的一部分进入单行日志。
  const url = '/_nuxt/start.css?token=fixture-asset'
  Object.defineProperty(stylesheet, 'target', { value: { tagName: 'LINK', getAttribute: name =>
    name === 'rel' ? 'stylesheet' : url } })
  browser.dispatchEvent(stylesheet)
  assert.deepEqual(sent.slice(3).map(entry => entry.event), ['app_error', 'resource_load_failed'])
  assert.equal(sent[4].file, url)
  assert.equal(sent[4].cause, 'LINK 元素加载失败：' + url)
  const unmount = hooks.get('unmount')
  unmount()
  browser.dispatchEvent(new ErrorEvent('error', { error: new Error('卸载后') }))
  assert.equal(sent.length, 5)
})
