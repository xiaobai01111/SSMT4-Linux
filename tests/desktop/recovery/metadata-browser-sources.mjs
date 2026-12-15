// 对照原生回执与中英文真实窗口：空观测只提示复查，不生成恢复方向或公开来源标识。

import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { createServer } from 'node:net'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { translate } from '../../../src/shared/translate.ts'
import { until } from '../common/desktop-probe-cdp.mjs'

const digest = origin => createHash('sha256').update(origin).digest('hex')
const bookmarkKey = digest('file://')
const bookmarkRow = `tr[data-kind="browser-bookmarks"][data-key="${bookmarkKey}"]`
const summary = '#metadata-browser-sources'
const details = '.advanced-panel details.tech-details'
const detailsOpen = `document.querySelector('${details}').open`
const toggle = '#metadata-toggle-groups'
const copyKey = 'dataRecovery.center.overview.browserSourcesPending'

async function seedSources(sessionId, nativeCommand) {
  // 两个回环端口同时领取以确保不同。历史来源只登记空观测，不建立业务记录或可信头。
  const servers = [createServer(), createServer()]
  try {
    await Promise.all(servers.map(server => once(server.listen(0, '127.0.0.1'), 'listening')))
    return servers.map(server => {
      const origin = `http://127.0.0.1:${server.address().port}`
      // 通过宿主的首次握手登记，确保报告来自实际的观测流程。
      nativeCommand(['ui-metadata', 'browser-observe', sessionId, origin, 'start'], { records: {}, unreadable: [], credentials: [] })
      return digest(origin)
    })
  } finally {
    for (const server of servers) server.close()
  }
}

function verifyNative(report, keys) {
  assert.equal(report.mode, 'normal')
  assert.equal(report.pending, false)
  // 一个真实 file:// 收藏充当对照，避免整个浏览器分组被隐藏时也通过。
  assert.ok(report.items.some(row => row.kind === 'browser-bookmarks' && row.key === bookmarkKey
    && row.generation > 0 && row.state === 'consistent'), '真实收藏仍有已核对的可信记录')
  const rows = report.items.filter(row => keys.includes(row.key))
  assert.deepEqual(rows.map(row => row.key).sort(), [...keys].sort())
  // 无基线来源既没有可恢复字段，也不能据此生成确认回执。
  for (const { kind, state, generation, fields, actions, receiptState, receiptGroup } of rows) {
    assert.deepEqual({ kind, state, generation, fields, actions, receiptState, receiptGroup }, {
      kind: 'browser', state: 'runtime-pending', generation: 0, fields: [], actions: [], receiptState: undefined, receiptGroup: undefined,
    })
  }
}

async function verifyOverview(page, language, count) {
  const expectedCopy = translate(language, copyKey, { n: count })
  const attentionLabel = JSON.stringify(translate(language, 'dataRecovery.center.overview.metric.attention'))
  // 窗口就绪可能早于校验回执；按钮可用后再读取同一轮的文案和计数。
  const view = await until(() => page.run(`(() => {
    const banners = [...document.querySelectorAll('${summary}')].filter(banner => banner.checkVisibility())
    if (!banners.length || !document.querySelector('${summary} button:enabled')) return
    return { language: document.documentElement.lang, messages: banners.map(banner => banner.querySelector('[role=status]').innerText.trim()),
      button: document.querySelector('${summary} button').innerText.trim(),
      health: document.querySelector('#recovery-overview-heading').innerText.trim(),
      attention: [...document.querySelectorAll('.health-kpi')].find(item => item.querySelector('dt').innerText.trim() ===
        ${attentionLabel})?.querySelector('strong').innerText.trim() }
  })()`), '可见的浏览器来源汇总和复查按钮')
  assert.equal(view.language, language)
  assert.deepEqual(view.messages, [expectedCopy])
  assert.equal(view.button, translate(language, 'dataRecovery.check'))
  assert.notEqual(view.health, translate(language, 'dataRecovery.center.overview.consistency.healthy'))
  assert.equal(view.attention, '0')
}

async function verifyDetails(page, keys, sourcesVisible) {

  // 展开所有方向表，避免把折叠误当作移除。真实 file:// 收藏应仍在。
  await page.click(toggle)
  await until(() => page.run(`document.querySelector('${bookmarkRow}')?.checkVisibility()`), '方向表中的实际收藏')
  assert.equal(await page.run(`${JSON.stringify(keys)}.some(key => document.querySelector('tr[data-key="' + key + '"]'))`), false)
  // 来源摘要不能出现在折叠摘要或其他区域，只有主动展开技术详情才可见。
  assert.equal(await page.run(sourcesVisible), false)
  await page.click(`${details} > summary`)
  const codes = await until(() => page.run(`(() => {
    const ids = [...document.querySelectorAll('${details} li code')].filter(code => code.checkVisibility()).map(code => code.innerText.trim())
    return ${detailsOpen} && ids.length === ${keys.length} && ids
  })()`), '打开高级明细并显示两个来源标识')
  assert.deepEqual(codes.sort(), [...keys].sort())
  await page.click(`${details} > summary`)
  await until(() => page.run(`!(${sourcesVisible})`), '关闭高级明细并收起哈希')
}

async function verifyRefresh(page, home) {
  // 对同一只读连接比较 data_version 才能观察宿主提交；窗口报错也须释放连接。
  using index = new DatabaseSync(join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3'), { readOnly: true })
  // 未变化的报告 ID 可以相同。真实复查重读收藏并写入索引，页面收到结果后恢复默认折叠。
  const version = () => index.prepare('PRAGMA data_version').get().data_version
  const before = version()
  await page.click(`${summary} button`)
  await until(async () => version() !== before && await page.run(`Boolean(document.querySelector('${summary} button:enabled'))
    && !document.querySelector('${bookmarkRow}')?.checkVisibility()`), '原生复查落库且窗口已收到新报告')
}

export async function proveBrowserSources(first, { home, enterNormal, bookmark, nativeCommand, status, maintenance, start, pageAt, quit }) {
  await enterNormal(first)
  await bookmark(first, true)
  const sessionId = await until(async () => {
    const report = await status()
    return report.mode === 'normal' && report.sessionId
  }, '登记空来源所需的正常会话')
  const keys = await seedSources(sessionId, nativeCommand)
  const visibleHashes = `${JSON.stringify(keys)}.some(key => document.body.innerText.includes(key))`
  const sourcesVisible = `${detailsOpen} || ${visibleHashes}`
  await quit(first)

  // 首窗可交互时原生观测可能未结束，等待实际收藏重新确认为可信记录。
  const ready = async () => until(async () => {
    const report = await status()
    return report.sessionId && report.items.some(row => row.kind === 'browser-bookmarks' && row.key === bookmarkKey
      && row.generation > 0 && row.state === 'consistent') && report
  }, '真实静态来源已完成浏览器观测')

  assert.notEqual(translate('zh-CN', copyKey), translate('en', copyKey))
  // 每种语种都重启并读取真实回执，不在页面内替换翻译或报告。
  for (const [round, language] of ['zh-CN', 'en'].entries()) {
    nativeCommand(['ui-preferences', 'language', language])
    start()
    const page = await pageAt(round + 1)
    verifyNative(await ready(), keys)
    await maintenance(page)
    await verifyOverview(page, language, keys.length)
    await verifyDetails(page, keys, sourcesVisible)
    await verifyRefresh(page, home)
    // 落库后空观测仍无可操作项目，窗口收到回执后也不再公开摘要。
    verifyNative(await status(), keys)
    assert.equal(await page.run(sourcesVisible), false)
    await quit(page)
  }
  console.log('通过：两个无基线的浏览器来源仅聚合提示，中英文窗口可开关高级明细及实际复查。')
}
