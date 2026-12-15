import assert from 'node:assert/strict'
import test from 'node:test'
import { createMemoryHistory, createRouter } from 'vue-router'

async function setupPlugin(t) {
  const sent = []
  const hooks = new Map()
  const unmount = []
  const router = createRouter({ history: createMemoryHistory(), routes: [
    { name: 'home', path: '/', component: {} },
    { name: 'settings', path: '/settings', component: {} },
    { name: 'downloads', path: '/downloads', component: {} },
  ] })
  const app = {
    $router: router, hook: (name, handler) => hooks.set(name, handler),
    vueApp: { onUnmount: handler => unmount.push(handler) },
  }
  const browser = new EventTarget()
  browser.ssmt4Logging = { async write(event) { sent.push(event) } }
  // Node 不运行 Nuxt 自动导入。测试用同一个客户端插件，仅替换注册入口和文档事件目标。
  globalThis.window = browser
  globalThis.defineNuxtPlugin = plugin => plugin
  t.after(() => {
    delete globalThis.window
    delete globalThis.defineNuxtPlugin
  })
  const { default: plugin } = await import('../../../src/plugins/logging.client.ts')
  plugin.setup(app)
  return { browser, router, hooks, unmount: () => unmount.forEach(stop => stop()), sent }
}

test('Nuxt 采集 Vue 和浏览器故障，不输出页面挂载调试日志', async t => {
  const { browser, hooks, unmount, sent } = await setupPlugin(t)
  const vueError = hooks.get('vue:error')

  const componentError = new Error('示例 Vue 错误')
  vueError(componentError, null, 'mounted hook')
  // 模拟 Vue 转交给浏览器的同一异常，以及没有脚本诊断数据的资源错误。
  const bubbled = new ErrorEvent('error', { error: componentError, cancelable: true })
  assert.equal(browser.dispatchEvent(bubbled), false)
  const resource = new Event('error', { cancelable: true })
  assert.equal(browser.dispatchEvent(resource), true)

  const script = new ErrorEvent('error', {
    error: new Error('示例脚本错误'), filename: 'https://user:fixture-auth@example.test/script.js#fixture-fragment', lineno: 21, cancelable: true,
  })
  assert.equal(browser.dispatchEvent(script), false)
  // Node 没有 PromiseRejectionEvent 构造函数，reason 仍与浏览器实际事件一致。
  const promise = Object.assign(new Event('unhandledrejection', { cancelable: true }), { reason: '示例拒绝' })
  assert.equal(browser.dispatchEvent(promise), false)

  assert.deepEqual(sent.map(event => event.event), ['vue_error', 'window_error', 'unhandled_rejection'])
  assert.ok(sent.every(event => event.level === 'ERROR'))
  assert.match(sent[0].message, /mounted hook/)
  assert.equal(sent[0].stack, componentError.stack)
  assert.equal(sent[1].file, 'https://example.test/script.js')
  assert.equal(sent[1].line, 21)
  assert.equal(sent[2].cause, promise.reason)
  // 卸载后窗口事件与已销毁的 Vue 应用无关。
  const appError = hooks.get('app:error')
  appError(componentError)
  appError(new Error('初始化失败'))
  const stylesheet = new Event('error')
  // 资源错误可以保留文件位置，但相对 URL 的凭据不能进入 file 或 cause。
  const url = '/_nuxt/start.css?token=fixture-asset#fixture-hash'
  Object.defineProperty(stylesheet, 'target', { value: { tagName: 'LINK', getAttribute: name =>
    name === 'rel' ? 'stylesheet' : url } })
  browser.dispatchEvent(stylesheet)
  assert.deepEqual(sent.slice(3).map(entry => entry.event), ['app_error', 'resource_load_failed'])
  assert.equal(sent[4].file, '/_nuxt/start.css')
  assert.equal(sent[4].cause, 'LINK 元素加载失败')
  const image = new Event('error')
  Object.defineProperty(image, 'target', { value: { tagName: 'IMG', getAttribute: () => 'data:image/png;base64,fixture-payload' } })
  browser.dispatchEvent(image)
  assert.equal(sent[5].file, undefined)
  assert.equal(sent[5].cause, 'IMG 元素加载失败')
  const evidence = JSON.stringify(sent)
  assert.doesNotMatch(evidence, /fixture-(?:auth|fragment|asset|hash|payload)/, '全局故障诊断不得保留资源 URL 的凭据和正文')
  unmount()
  browser.dispatchEvent(new ErrorEvent('error', { error: new Error('卸载后') }))
  assert.equal(sent.length, 6)
})

test('已提交的页面切换为 INFO，首次载入、查询变动和取消的导航不记录', async t => {
  const { router, hooks, unmount, sent } = await setupPlugin(t)
  // 初始深链接在挂载前完成；它的查询参数不应进入导航记录。
  await router.push('/?token=initial')
  const mounted = hooks.get('app:mounted')
  mounted()
  await router.push('/settings?token=secret#fragment')
  // 同一页的查询变化不是第二次页面切换，也不能泄露令牌。
  await router.push('/settings?token=changed')
  // 真实路由守卫拒绝切换时，当前页面依然是设置。
  router.beforeEach(to => to.name === 'downloads' ? false : undefined)
  await router.push('/downloads')
  assert.deepEqual(sent.map(({ level, module, event, message }) => ({ level, module, event, message })), [
    { level: 'INFO', module: 'frontend.router', event: 'navigation', message: '页面导航：home → settings' },
  ])
  // 卸载会移除守卫，之后重用路由器不应继续产生日志。
  unmount()
  await router.push('/')
  assert.equal(sent.length, 1)
})
