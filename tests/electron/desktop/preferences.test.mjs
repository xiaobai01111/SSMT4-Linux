import assert from 'node:assert/strict'
import test from 'node:test'
import { bindPreferences } from '../../../electron/ipc/settings.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

test('当前主帧按操作顺序存取偏好，失败后仍可重试', async () => {
  const url = new URL('file:///tmp/ssmt4/index.html')
  let invoke, token, preview
  // 使用窗口级处理器捕获请求，避免测试绑定进程全局通道。
  const contents = {
    mainFrame: { url: url.href },
    ipc: {
      handle(name, fn) {
        if (name === 'ssmt4:github-token') token = fn
        else { assert.equal(name, 'ssmt4:preferences'); invoke = fn }
      },
      on(name, fn) { assert.equal(name, 'ssmt4:preview-titlebar'); preview = fn },
    },
  }
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const calls = []
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  // 第一次合法操作模拟磁盘写入失败。随后发起的读取仍应收到自己的回执。
  const access = async args => {
    calls.push(args)
    if (calls.length === 1) throw new Error('只读配置目录')
    return { theme: 'dark', language: 'en' }
  }
  const heights = []
  bindPreferences(contents, url, {
    initial: { theme: 'system', language: 'zh-CN' }, access, previewTitlebarHeight: height => heights.push(height),
  })
  // 越界值和来自其他帧的拖动都应忽略；停止预览也不触发存储。
  preview(event, 54)
  preview(event, 23)
  preview({ ...event, senderFrame: null }, 32)
  preview(event, null)
  assert.deepEqual(heights, [54, null])
  assert.deepEqual(calls, [])
  // 只有当前窗口主帧能读写枚举项，拒绝的请求不会启动助手。
  assert.equal(await invoke({ ...event, senderFrame: null }), null)
  // 令牌与普通偏好使用独立入口；非法令牌不能进入原生助手。
  assert.equal(await token({ ...event, senderFrame: null }, null), null)
  assert.equal(await token(event, ''), null)
  assert.equal(await token(event, 'invalid token'), null)
  assert.equal(await token(event, 'x'.repeat(257)), null)
  assert.equal(await invoke(event, 'theme', 'other'), null)
  assert.equal(await invoke(event, 'language'), null)
  assert.equal(await invoke(event, 'titlebarHeight', 81), null)
  assert.equal(await invoke(event, 'showLinks', 'false'), null)
  assert.equal(await invoke(event, 'showPlugins', true), null)
  assert.equal(await invoke(event, 'showHome', false), null)
  // 不逐条等待，以覆盖写入失败时下一个操作已经排队的情况。
  const writes = [invoke(event, 'theme', 'light'), invoke(event, 'contentOpacity', 75), invoke(event, 'appearance', 'default'), invoke(event)]
  // 同一轮提交的读操作必须排在修改和重置之后，才能观察到最后一次成功写入。
  const results = await Promise.all(writes)
  assert.deepEqual(calls, [['theme', 'light'], ['contentOpacity', 75], ['appearance', 'default'], []])
  assert.deepEqual(logs.map(entry => entry.level), ['ERROR', 'INFO', 'INFO'])
  const [failure] = logs
  assert.equal(failure.cause, '只读配置目录')
  assert.equal(results[0].operationId, failure.operationId)
  assert.equal(results[0].error, 'PREFERENCES_SAVE_FAILED')
  assert.deepEqual(results[3], { theme: 'dark', language: 'en' })
})

test('首次页面读取沿用窗口偏好，刷新重新读取其他会话的修改', async () => {
  const page = new URL('file:///tmp/ssmt4/index.html')
  const handlers = new Map()
  const register = (key, handler) => handlers.set(key, handler)
  const contents = { mainFrame: { url: page.href }, ipc: { handle: register, on: register } }
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const initial = { theme: 'dark', language: 'en' }, saved = { theme: 'light', language: 'zh-CN' }
  bindPreferences(contents, page, { initial, access: async () => saved })
  const invoke = handlers.get('ssmt4:preferences')
  // 未获授权的子帧既不读取偏好，也不能消耗主帧的启动快照。
  assert.equal(await invoke({ ...event, senderFrame: null }), null)
  assert.deepEqual(await invoke(event), initial)
  assert.deepEqual(await invoke(event), saved)
})
