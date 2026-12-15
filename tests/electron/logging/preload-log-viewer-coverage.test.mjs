import assert from 'node:assert/strict'
import { test } from 'node:test'
import preload from '../fixtures/coverage-preload.cjs'

const load = flags => preload.loadPreload(new URL('../../../electron/entry/log-viewer.cjs', import.meta.url), flags)

test('日志窗口接收已选语言及词条，而不继承设置页的能力', async () => {
  // 词条含空格、中文与保留字符，覆盖真实的编码传递而非 ASCII 巧合。
  // 同一入口也能在没有用户语言参数时回到安全的默认词条。
  const messages = { 'logViewer.refresh': 'Reload 日志 / 10%' }
  const flags = ['--ssmt4-log-language=en', '--ssmt4-log-messages=' + encodeURIComponent(JSON.stringify(messages))]
  const viewer = load(flags)
  assert.equal(viewer.ssmt4LiveLogs.language, 'en')
  assert.deepEqual(viewer.ssmt4LiveLogs.messages, messages)
  assert.equal(viewer.ssmt4Desktop, undefined)
  assert.equal(viewer.ssmt4Diagnostics, undefined)
  assert.deepEqual(await viewer.ssmt4LiveLogs.page(), { channel: 'ssmt4:diagnostics:live-page', args: [] })
  const defaults = load().ssmt4LiveLogs
  assert.equal(defaults.language, 'zh-CN')
  assert.deepEqual(defaults.messages, {})
})

test('历史列表和内容使用受控动作并保留可公开错误', async () => {
  const { ssmt4LiveLogs: logs, renderer } = load()
  // 假宿主回执让测试检查查询名称和文件名，而不读取系统日志目录。
  renderer.invoke = async (channel, ...args) => ({ ok: true, value: { channel, args } })
  assert.deepEqual(await logs.logFiles(), { channel: 'ssmt4:diagnostics:history', args: ['logFiles'] })
  const file = 'ssmt4-2026-10-01.log'
  assert.deepEqual(await logs.logFile(file), { channel: 'ssmt4:diagnostics:history', args: ['logFile', file] })
  const issue = { error: '日记档不存在 [诊断 abc]', operationId: 'abc' }
  renderer.invoke = async () => issue
  assert.deepEqual(await logs.logFile(file), issue)
  // 传输中断只显示可翻译的占位提示，不暴露宿主的内部文件名。
  renderer.invoke = async () => { throw new Error('/private/socket') }
  await assert.rejects(logs.logFiles(), { message: 'LOG_VIEWER_HISTORY_READ_FAILED' })
})
