import assert from 'node:assert/strict'
import { test } from 'node:test'
import preload from '../fixtures/coverage-preload.cjs'

const load = (flags, sandboxed) => preload.loadPreload(new URL('../../../electron/preload.cjs', import.meta.url), flags, sandboxed)

test('启动提示和日志会话仅来自本次宿主参数', () => {
  // 资源提示与真实沙盒状态来自不同标记；缺失时都不能冒充启用。
  const session = 'e9976375-0036-4af6-8922-18fc6f907b15'
  const started = load(['--ssmt4-log-session=' + session, '--ssmt4-resource-missing'], true)
  assert.equal(started.ssmt4Logging.sessionId, session)
  assert.equal(started.ssmt4Desktop.resourceMissing, true)
  assert.equal(started.ssmt4Desktop.rendererSandboxed, true)
  const defaults = load(['--ssmt4-log-session=' + session.replace('-4af6-', '-5af6-')], 'true')
  assert.equal(defaults.ssmt4Logging.sessionId, undefined)
  assert.equal(defaults.ssmt4Desktop.resourceMissing, false)
  assert.equal(defaults.ssmt4Desktop.rendererSandboxed, false)
  // 页面只得到这些对象，不得到可自行选择通道的通用 IPC 代理。
  assert.deepEqual(Object.keys(defaults).sort(), ['renderer', 'sent', 'ssmt4Desktop', 'ssmt4Diagnostics', 'ssmt4Logging', 'ssmt4Preferences'])
})

test('单条日志写入不返回内部信息，批量日志保留写入计数', async () => {
  const { ssmt4Logging: logs, renderer } = load()
  const entry = { level: 'INFO', module: 'library', event: 'refresh', message: '目录已刷新' }
  renderer.invoke = async (channel, data) => {
    assert.equal(channel, 'ssmt4:logging:write')
    assert.deepEqual(data, Array.isArray(data) ? [entry, entry] : entry)
    return Array.isArray(data) ? { accepted: 1, dropped: 1 } : 'ok'
  }
  // 单条没有可用于比较的游标；批量才能把丢弃条数展示给使用方。
  const single = await logs.write(entry)
  assert.equal(single, undefined)
  assert.deepEqual(await logs.writeBatch([entry, entry]), { accepted: 1, dropped: 1 })
  // 计数不能用字符串代替，否则上层累计会拼接文本。
  renderer.invoke = async () => ({ accepted: 1, dropped: '1' })
  await assert.rejects(logs.writeBatch([entry]), { message: 'LOG_FORWARD_UNAVAILABLE' })
})

test('记录失败只暴露预加载端的安全诊断', async () => {
  const { ssmt4Logging: logs, renderer } = load()
  const entry = { message: '测试记录' }
  // 未授权与数据错误使用不同的通信标识，其余底层异常统一收敛。
  renderer.invoke = async () => 'unauthorized'
  const unauthorized = logs.write(entry)
  await assert.rejects(unauthorized, { message: 'LOG_FORWARD_UNAUTHORIZED' })
  renderer.invoke = async () => 'invalid'
  const invalid = logs.write(entry)
  await assert.rejects(invalid, { message: 'LOG_FORWARD_INVALID' })
  renderer.invoke = async () => { throw new Error('/private/socket') }
  const unavailable = logs.write(entry)
  await assert.rejects(unavailable, { message: 'LOG_FORWARD_UNAVAILABLE' })
})

test('设置页只交付允许的日志存储配置与安全回执', async () => {
  const { ssmt4Diagnostics: diagnostics, renderer } = load()
  const policy = { maxBytes: 1024 }
  // 打开窗口不需要把宿主内部的额外成功字段交给设置页。
  const calls = []
  renderer.invoke = async (channel, ...args) => {
    calls.push({ channel, args })
    return { ok: true, value: { channel, args } }
  }
  assert.equal(await diagnostics.openViewer(), undefined)
  assert.deepEqual(calls[0], { channel: 'ssmt4:diagnostics:open-viewer', args: [] })
  assert.deepEqual(await diagnostics.storagePolicy(), { channel: 'ssmt4:diagnostics:storage-policy', args: [] })
  assert.deepEqual(await diagnostics.storagePolicy('form'), { channel: 'ssmt4:diagnostics:storage-policy', args: ['form'] })
  assert.deepEqual(await diagnostics.setStoragePolicy(policy), { channel: 'ssmt4:diagnostics:set-storage-policy', args: [policy] })
  const issue = { error: '无法打开日志窗口 [诊断 abc]', operationId: 'abc' }
  renderer.invoke = async () => issue
  assert.deepEqual(await diagnostics.openViewer(), issue)
  renderer.invoke = async () => false
  assert.equal(await diagnostics.openViewer(), null)
  // 主进程可能随窗口关闭而消失，不向页面传播原始错误。
  renderer.invoke = async () => { throw new Error('/private/socket') }
  await assert.rejects(diagnostics.storagePolicy(), { message: 'DIAGNOSTICS_IPC_UNAVAILABLE' })
  await assert.rejects(diagnostics.setStoragePolicy(policy), { message: 'DIAGNOSTICS_IPC_UNAVAILABLE' })
})

test('界面偏好通过固定通道写入，标题栏预览不触发保存', async () => {
  const { ssmt4Preferences: preferences, sent } = load()
  // 令牌的清除和查询保留实参数量，不能把 null 省略成无参数读取。
  const stored = await preferences.read()
  assert.deepEqual(stored, { channel: 'ssmt4:preferences', args: [] })
  assert.deepEqual(await preferences.set('language', 'en'), { channel: 'ssmt4:preferences', args: ['language', 'en'] })
  assert.deepEqual(await preferences.githubToken(), { channel: 'ssmt4:github-token', args: [] })
  assert.deepEqual(await preferences.githubToken(null), { channel: 'ssmt4:github-token', args: [null] })
  // 拖动时只预览高度，不应该触发偏好处理器落盘。
  preferences.previewTitlebarHeight(48)
  assert.deepEqual(sent, [['ssmt4:preview-titlebar', 48]])
})
