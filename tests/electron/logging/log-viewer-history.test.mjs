import assert from 'node:assert/strict'
import test from 'node:test'
import { createHarness } from '../fixtures/live-log-viewer-harness.mjs'

const newest = '2026-11-27-[5b6f4bd9-ea9f-4cc9-bd64-aa0180179544].log'
const older = '2026-11-26-[13842516-ff62-487f-9462-d1c2a11ef780].log'
// 等待已入队的异步读取完成，不推进实时轮询计时器。
const readingFinished = () => new Promise(resolve => setImmediate(resolve))

test('历史按写者顺序显示同一批日志文件，刷新保留选择，实时读取仍继续', async () => {
  // 规范日志行可以携带标记样式的正文；原样显示但不能生成子节点。
  const records = [
    '2026-11-27 14:44:37.879 INFO [core.boot] started',
    '2026-11-27 14:44:38.000 ERROR [game.runtime] <img src=x>',
  ]
  const live = '2026-11-27 14:45:00.000 WARNING [runtime.proton] new event'
  const calls = []
  const { element, advance } = createHarness({
    language: 'en', pages: [{ events: [], skipped: 0 }, { events: [live], skipped: 0 }],
    history: {
      logFiles: async () => { calls.push('list'); return [newest, older] },
      logFile: async name => { calls.push(name); return name === newest ? records : [] },
    },
  })
  // 首次显示实时视图不需要向写者枚举已保存的日志。
  await readingFinished()
  assert.deepEqual(calls, [])
  const historyButton = element('show-log-history')
  historyButton.dispatch('click')
  await readingFinished()
  assert.equal(historyButton.textContent, 'Saved logs')
  assert.equal(historyButton.getAttribute('aria-pressed'), 'true')
  assert.equal(element('live-logs').hidden, true)
  assert.equal(element('log-history').hidden, false)
  const select = element('history-log-file')
  assert.deepEqual(select.children.map(option => option.textContent), [newest, older])
  assert.equal(select.value, newest)
  const lines = element('history-log-lines')
  assert.equal(lines.textContent, records.join('\n'))
  assert.equal(lines.childElementCount, 0)

  // 有文件但没有完整行时，使用区别于空目录的提示。
  select.value = older
  select.dispatch('change')
  await readingFinished()
  assert.equal(element('history-status').textContent, 'No complete lines in this file.')
  element('refresh-log-history').dispatch('click')
  // 刷新会重读内容，但仍采用写者的目录顺序并保留有效选择。
  await readingFinished()
  assert.equal(select.value, older)
  assert.deepEqual(calls, ['list', newest, older, 'list', older])
  assert.equal(lines.textContent, '')

  // 手动推进同一个实时计时器，证明历史并未停止接收。
  await advance()
  element('show-live-logs').dispatch('click')
  assert.equal(element('log-history').hidden, true)
  assert.equal(element('live-log-events').children[0].textContent, live)
})

test('历史显示固定错误且可刷新，退出后忽略未完成的读取', async () => {
  const reply = Promise.withResolvers()
  const loaded = '2026-11-27 14:44:37.879 INFO [core] already loaded'
  // 保留普通拒绝和带诊断号的正文失败；最后一次重试在关窗后才返回。
  let attempt = 0
  const { element, windowListeners, notices } = createHarness({
    history: {
      logFiles: async () => {
        if (++attempt === 2) throw new Error('/private/fixture')
        return [newest]
      },
      logFile: () => attempt === 1 ? Promise.resolve([loaded]) : attempt === 3
        ? Promise.resolve({ error: '/private/fixture', operationId: 'e973d880-00bf-4c92-9ce0-64a8ad90ef2e' })
        : reply.promise,
    },
  })
  element('show-log-history').dispatch('click')
  await readingFinished()
  assert.equal(element('history-log-lines').textContent, loaded)
  const refresh = element('refresh-log-history')
  assert.equal(refresh.disabled, false)
  refresh.dispatch('click')
  await readingFinished()
  // 拒绝回包不应泄漏宿主路径，也不能清除上一次成功读取的文件。
  assert.equal(notices[0].text, '无法读取历史日志。')
  assert.equal(notices[0].type, 'error')
  assert.equal(notices[0].action.children, '重试')
  assert.equal(element('history-log-lines').textContent, loaded)
  assert.equal(element('history-log-source').textContent, newest)
  await notices[0].action.props.onClick()
  // 带诊断号的失败替换上一张重试卡片，而非额外堆叠。
  assert.equal(notices[0].closed, true)
  assert.equal(notices[1].text, '无法读取历史日志。 [诊断 e973d880-00bf-4c92-9ce0-64a8ad90ef2e]')
  const retrying = notices[1].action.props.onClick()
  await readingFinished()
  assert.equal(refresh.disabled, true)
  // 请求开始后控件应保持忙碌，直到回执到达或页面退出。
  assert.equal(element('history-status').textContent, '正在读取…')
  assert.equal(notices[1].action.props.disabled, true)
  for (const fn of windowListeners.get('pagehide') ?? []) fn()
  reply.resolve(['2026-11-27 14:44:37.879 ERROR [core] 关窗后不应出现'])
  await retrying
  assert.equal(notices[1].closed, true)
  assert.equal(element('history-log-lines').textContent, loaded)
})

test('空目录不读取正文，关窗后丢弃尚未返回的目录', async () => {
  const reply = Promise.withResolvers()
  let attempt = 0
  const filesRead = []
  const { element, windowListeners, notices } = createHarness({
    history: {
      logFiles: async () => attempt++ ? reply.promise : [],
      logFile: async name => { filesRead.push(name); return [] },
    },
  })
  element('show-log-history').dispatch('click')
  await readingFinished()
  assert.equal(element('history-status').textContent, '没有已保存的日志。')
  const select = element('history-log-file')
  assert.equal(select.disabled, true)
  // 延迟目录而非正文，验证首次异步阶段也遵守相同的关闭边界。
  element('refresh-log-history').dispatch('click')
  for (const fn of windowListeners.get('pagehide') ?? []) fn()
  reply.resolve([newest])
  await readingFinished()
  // 退出后连被动更新也不可发生：不填目录、不再请求正文、不弹错误。
  assert.deepEqual(select.children, [])
  assert.deepEqual(filesRead, [])
  assert.equal(notices.length, 0)
})

test('手选旧日志仅在渲染器读取尾部，并忽略先前文件的迟到结果', async () => {
  const { element, notices } = createHarness()
  element('show-log-history').dispatch('click')
  const picker = element('external-log-file')
  // 手选文件只交给浏览器 File API；不会走写者的历史 IPC。
  const preview = element('external-log-preview')
  const late = Promise.withResolvers()
  // 文件选择代次独立于历史加载，旧文件的迟到结果不能覆盖新预览。
  picker.files = [{ name: 'late.log', size: 1, slice: () => ({ text: () => late.promise }) }]
  picker.dispatch('change')
  picker.files = [{
    name: 'tail.log',
    size: 300 * 1024,
    // 验证真正传给 File.slice 的偏移，而非仅检查界面的截断说明。
    slice(start) {
      assert.equal(start, 44 * 1024)
      return { text: async () => '<script>tail</script>' }
    },
  }]
  picker.dispatch('change')
  late.resolve('不应替换所选文件')
  // 即使先选文件最后完成，也必须按纯文本呈现最后一次选择。
  await readingFinished()
  assert.equal(preview.hidden, false)
  assert.equal(preview.textContent, '<script>tail</script>')
  assert.equal(preview.childElementCount, 0)
  assert.equal(element('external-log-status').textContent, '')
  assert.equal(notices[0].type, 'warning')
  assert.equal(notices[0].text, '仅显示最后 256 KiB。')

  let fail = true
  picker.files = [{ name: 'retry.log', size: 1, slice: () => ({ text: async () => {
    if (fail) throw new Error('/private/local-read')
    return 'read on retry'
  } }) }]
  picker.dispatch('change')
  await readingFinished()
  // 新文件失败时仍显示上一份成功预览，但它的截断通知必须让位于读取错误。
  assert.equal(notices[0].closed, true)
  assert.equal(notices[1].text, '无法读取所选日志。')
  assert.equal(preview.textContent, '<script>tail</script>')
  assert.equal(element('external-log-source').textContent, 'tail.log')
  fail = false
  await notices[1].action.props.onClick()
  assert.equal(notices[1].closed, true)
  assert.equal(preview.textContent, 'read on retry')
  assert.equal(element('external-log-source').textContent, 'retry.log')
})
