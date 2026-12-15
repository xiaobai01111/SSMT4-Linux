import assert from 'node:assert/strict'
import { until } from '../common/desktop-probe-cdp.mjs'

// 普通模式接收前端告警；每轮 112 条，为 Rust 的 128 条告警队列留余量。
const batchSize = 56
const waveSize = batchSize * 2
const eventCount = waveSize * 3
const rowCap = 256
// 门槛包含 IPC、正常轮询与布局，不是单机帧时间基准。
const timeCapMs = 8_000
const marker = index => `gui_perf_burst_${index}`

async function writeBatch(page, offset) {
  // 正文必须唯一，否则写者合并相邻重复行后不能撑满查看器。
  const events = Array.from({ length: batchSize }, (_, index) => ({
    level: 'WARNING', module: 'ui', target: 'frontend.ui', event: 'gui_perf_burst', message: marker(offset + index + 1),
  }))
  const reply = await page.run(`window.ssmt4Logging.writeBatch(${JSON.stringify(events)})`)
  assert.deepEqual(reply, { accepted: batchSize, dropped: 0 }, `第 ${offset + 1} 条起的日志批次未完整入队`)
}

async function waitForWave(view, end, started) {
  return until(async () => {
    // 入队回执不等于已渲染；最后一行还必须位于自动跟随的可滚动视口内。
    const { rows, visible } = await view.run(`(() => {
      const list = document.getElementById('live-log-events')
      const rows = list.childElementCount
      const last = [...list.children].find(row => row.textContent.endsWith(${JSON.stringify(marker(end))}))
      if (!last?.checkVisibility()) return { rows, visible: false }
      const { top, bottom } = last.getBoundingClientRect()
      const viewport = document.getElementById('live-log-scroll').getBoundingClientRect()
      return { rows, visible: top < viewport.bottom && bottom > viewport.top }
    })()`)
    const elapsed = Math.ceil(performance.now() - started)
    assert.ok(rows <= rowCap, `实时日志 DOM 为 ${rows} 行，超过上限 ${rowCap} 行`)
    assert.ok(elapsed <= timeCapMs, `实时日志突发到第 ${end}/${eventCount} 条耗时 ${elapsed} ms，超过上限 ${timeCapMs} ms`)
    return visible && { rows, elapsed }
  }, `实时突发日志第 ${end} 条可见`)
}

export async function exerciseLiveLogPerformance(page, view) {
  const started = performance.now()
  let sample
  // 每轮跨越单页上限，等产品轮询跟上才提交下一轮，不用固定休眠猜测队列状态。
  for (let offset = 0; offset < eventCount; offset += waveSize) {
    await writeBatch(page, offset)
    await writeBatch(page, offset + batchSize)
    sample = await waitForWave(view, offset + waveSize, started)
  }
  console.log(`通过：实时日志性能 ${eventCount} 条，${sample.elapsed} ms（上限 ${timeCapMs} ms），DOM ${sample.rows}/${rowCap} 行。`)
}
