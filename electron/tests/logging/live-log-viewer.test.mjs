import assert from 'node:assert/strict'
import test from 'node:test'
import { createHarness } from '../fixtures/live-log-viewer-harness.mjs'

test('实时窗口保留时间与等级标签、转义 HTML 并强制 256 条上限', async () => {
  // 超出界限的输入来自替身，用于独立验证渲染层容量。
  const events = Array.from({ length: 260 }, (_, index) => index === 259
    ? '2026-06-01 12:00:00.000 ERROR [frontend.ui] <script>alert(1)</script>'
    : `2026-06-01 12:00:00.000 INFO [game.runtime] msg-${String(index).padStart(3, '0')}`)
  const { element } = createHarness({
    pages: [{ events, next: 260, skipped: 0, reset: true }],
  })
  // 等待首个异步 poll 微任务完成并更新 DOM。
  await new Promise(resolve => setImmediate(resolve))

  const list = element('live-log-events')
  const count = element('live-log-count')
  const status = element('live-log-status')
  assert.equal(list.childElementCount, 256)
  // 统计显示的是渲染器中保留的行数，不是主进程游标。
  assert.equal(count.textContent, '256 / 256')
  assert.equal(status.textContent, '接收中')
  // 最早的 4 条记录应被淘汰，末尾保留纯文本转义后的脚本字符串。
  assert.ok(!list.textContent.includes('msg-003'))
  assert.ok(list.textContent.includes('msg-004'))
  assert.equal(list.children.at(-1).textContent, events.at(-1))
  assert.equal(list.children.at(-1).childElementCount, 0)
  assert.equal(list.children.at(-1).dataset.level, 'ERROR')
})

test('实时窗口支持按等级与关键字筛选，并可清空视图', async () => {
  // 两条记录分别命中不同等级，避免把所有行都误判为匹配。
  const events = [
    '2026-06-01 12:00:00.000 INFO [core.boot] started',
    '2026-06-01 12:00:01.000 WARNING [core.net] retrying',
  ]
  const { element, document } = createHarness({
    language: 'en',
    pages: [{ events, next: 2, skipped: 0, reset: true }],
  })
  await new Promise(resolve => setImmediate(resolve))

  const list = element('live-log-events')
  const level = element('live-log-level')
  const filter = element('live-log-filter')
  const count = element('live-log-count')
  const clear = element('live-log-clear')
  const empty = element('live-log-empty')
  const status = element('live-log-status')

  // 单独启动的查看器没有 Vue 主页面，文案与无障碍标签依赖预加载给出的语言。
  assert.equal(document.documentElement.lang, 'en')
  assert.equal(document.title, 'Log viewer')
  assert.equal(element('live-log-title').textContent, document.title)
  assert.equal(element('live-log-policy').textContent, 'Shows up to 256 events received after opening. Closing clears the display.')
  assert.equal(element('log-view-modes').getAttribute('aria-label'), 'Log views')
  assert.equal(level.getAttribute('aria-label'), 'Filter by severity')
  assert.equal(level.children[0].textContent, 'All levels')
  assert.equal(filter.getAttribute('aria-label'), 'Filter by component or message')
  assert.equal(filter.placeholder, 'Filter component or message…')

  assert.deepEqual(level.children.map(option => option.value), ['', 'DEBUG', 'INFO', 'WARNING', 'ERROR'])
  level.value = 'WARNING'
  level.dispatch('change')
  assert.equal(list.children[0].classList.contains('is-hidden'), true)
  assert.equal(list.children[1].classList.contains('is-hidden'), false)
  assert.equal(count.textContent, '1 / 2')

  // 文本筛选与等级叠加，未匹配的行仍应计入总数。
  filter.value = 'missing'
  filter.dispatch('input')
  assert.equal(count.textContent, '0 / 2')
  assert.equal(empty.classList.contains('is-hidden'), false)
  const hidden = empty.getAttribute('aria-hidden')
  assert.equal(hidden, 'false', '辅助技术也应收到空结果提示')

  // 清空不同于当前无匹配：两条记录都从列表移除，按钮会禁用。
  clear.dispatch('click')
  assert.equal(list.childElementCount, 0)
  assert.equal(clear.disabled, true)
  assert.equal(status.textContent, 'Waiting for new events…')
})

test('实时窗口正确反映重连、遗漏计数、置底滚动及退出清理', async () => {
  const { element, windowListeners, timers, advance, notices } = createHarness({
    // 空回包属于可恢复的宿主重连，而不是查看器 IPC 失败。
    pages: [
      null,
      { events: ['2026-06-01 12:00:00.000 ERROR [runtime.proton] boom'], next: 5, skipped: 3, reset: false },
    ],
  })
  await new Promise(resolve => setImmediate(resolve))
  // 首轮只返回空回执，下一轮才提供故障页和已知丢失数。
  const status = element('live-log-status')
  const pill = element('live-log-status-pill')
  assert.equal(status.textContent, '正在连接启动器日志写入服务…')
  assert.equal(status.tagName, 'SPAN')
  assert.ok(pill.className.includes('badge-ghost'))
  assert.equal(notices.length, 0)
  await advance()
  // 同一窗口恢复读写后保留这次回包的真实遗漏数。
  assert.equal(status.textContent, '接收中 · 已错过 3 条记录')
  assert.equal(notices.length, 1)
  assert.equal(notices[0].type, 'warning')
  assert.equal(notices[0].text, '已错过 3 条记录')

  const scroll = element('live-log-scroll')
  const bottom = element('live-log-bottom')
  scroll.scrollHeight = 500
  scroll.clientHeight = 100
  scroll.scrollTop = 20
  // 有事件且未贴底时应展示回到底部按钮。
  const list = element('live-log-events')
  scroll.dispatch('scroll')
  assert.equal(bottom.classList.contains('is-hidden'), false)
  bottom.dispatch('click')
  assert.equal(scroll.scrollTop, 500)
  assert.equal(bottom.classList.contains('is-hidden'), true)

  // 离开页面同时取消下一轮询并清除可见记录。
  for (const fn of windowListeners.get('pagehide') ?? []) fn()
  assert.equal(timers.size, 0)
  assert.equal(list.childElementCount, 0)
  assert.equal(notices[0].closed, true)
})

test('启动器和运行时使用同一行格式，换线后以新写者为准', async () => {
  const launcher = '2026-06-01 12:00:00.000 INFO [core.boot] started'
  const game = '2026-06-01 12:00:00.001 WARNING [game.runtime] probe'
  const runtime = '2026-06-01 12:00:00.002 ERROR [runtime.proton] failed'
  const replacement = '2026-06-01 12:00:00.003 DEBUG [core.boot] reconnected'
  const { element, advance, notices } = createHarness({
    pages: [
      { events: [launcher], skipped: 7, reset: true },
      { events: [game, runtime], skipped: 0, reset: false },
      { events: [replacement], skipped: 0, reset: true },
    ],
  })
  await new Promise(resolve => setImmediate(resolve))
  await advance()

  // 写者切换前，跨组件、跨等级的行仍按交付顺序展示。
  const list = element('live-log-events')
  assert.deepEqual(list.children.map(row => row.textContent), [launcher, game, runtime])
  const filter = element('live-log-filter')
  filter.value = 'Proton'
  filter.dispatch('input')
  assert.deepEqual(list.children.map(row => row.classList.contains('is-hidden')), [true, true, false])
  assert.equal(element('live-log-status').textContent, '接收中 · 已错过 7 条记录')
  assert.equal(notices.length, 1, '没有新遗漏时不重复提示')

  // reset 比普通空页更强：旧行和累计丢失量同时作废。
  await advance()
  assert.deepEqual(list.children.map(row => row.textContent), [replacement])
  assert.equal(element('live-log-status').textContent, '接收中')
  assert.equal(notices[0].closed, true)
})

test('查看器 IPC 被拒绝时显示固定错误且不再轮询', async () => {
  const { element, timers, notices } = createHarness({ pages: [new Error('/private/native-error')] })
  // 与宿主暂时没有回包不同：查看器授权已失效，下一轮不能继续请求。
  await new Promise(resolve => setImmediate(resolve))
  const status = element('live-log-status')
  assert.equal(status.textContent, '已断开')
  assert.equal(notices[0].type, 'error')
  assert.equal(notices[0].text, '实时日志连接不可用。')
  assert.equal(timers.size, 0)
})

test('实时读取失败保留数据和诊断号，自动恢复后关闭通知', async () => {
  const line = '2026-06-01 12:00:00.000 INFO [core.boot] ready'
  const operationId = 'e973d880-00bf-4c92-9ce0-64a8ad90ef2e'
  const { element, advance, notices } = createHarness({
    pages: [
      { events: [line], skipped: 0 },
      { error: '/private/writer', operationId },
      { error: '/private/writer', operationId: '73fd6602-3356-46fa-8b58-b30ab1a4f60a' },
      { events: [], skipped: 0 },
    ],
  })
  await new Promise(resolve => setImmediate(resolve))
  await advance()
  await advance()
  // 连续故障保留第一条可检索的诊断，直到收到一次正常回执。
  assert.equal(notices.length, 1)
  assert.equal(notices[0].text, `实时日志连接不可用。 [诊断 ${operationId}]`)
  assert.equal(notices[0].duration, 0)
  assert.equal(element('live-log-events').textContent, line)
  await advance()
  assert.equal(notices[0].closed, true)
  assert.equal(element('live-log-status').textContent, '接收中')
})

test('原生弹窗的重试卡片在 Escape 后恢复、随弹窗关闭迁移，并可由业务方移除', async () => {
  // 暂缓实时回执，手动计时器只推进通知的重挂载。
  const page = Promise.withResolvers()
  const retry = Promise.withResolvers()
  const { document, advance, notices, showNotice, windowListeners } = createHarness({ pages: [page.promise] })
  const modal = Object.assign(new EventTarget(), { open: true })
  document.activeElement = { closest: () => modal }
  const dispose = showNotice({ type: 'error', title: '读取失败', body: {
    text: '无法读取日志。', id: 'fixture-retry',
    action: { label: '重试', run: () => retry.promise },
  } })
  const [first] = notices
  assert.equal(first.appendTo, modal)
  const running = first.action.props.onClick()
  // Escape 由 Element Plus 关闭卡片，而不是由业务方撤销重试。
  first.dismiss()
  await advance()
  const second = notices[1]
  assert.equal(second.appendTo, modal)
  assert.equal(second.action.props.disabled, true)
  modal.open = false
  modal.dispatchEvent(new Event('close'))
  await advance()
  const third = notices[2]
  assert.equal(third.appendTo, undefined)
  assert.equal(third.action.props.disabled, true)
  retry.resolve()
  await running
  assert.equal(third.action.props.disabled, false)
  // 即使组件已排入下一次恢复，业务方撤销后也不能再出现卡片。
  third.dismiss()
  dispose()
  await advance()
  assert.equal(notices.length, 3)
  for (const leave of windowListeners.get('pagehide') ?? []) leave()
  page.resolve(null)
})
