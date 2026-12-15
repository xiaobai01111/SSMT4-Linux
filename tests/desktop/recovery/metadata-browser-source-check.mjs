import assert from 'node:assert/strict'
import { once } from 'node:events'
import { readFile, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { join } from 'node:path'
import { until } from '../common/desktop-probe-cdp.mjs'
import { editConfig } from '../common/desktop-probe-files.mjs'
import { seedBrowserArchive } from './metadata-browser-archive.mjs'
import { browserProfileRecords } from './metadata-browser-profile.mjs'
import { hash, identity, visibleText } from './metadata-previous-generation.mjs'
import { databaseReader, parkProfile, trusted } from './metadata-recovery-fixtures.mjs'

// 只核对可信一侧；同键的现场记录不能代表已登记的历史来源。
const result = '#metadata-browser-source-result'
const rowsFor = (report, key) => ['browser-bookmarks', 'browser-mod-preferences'].map(kind => trusted(report, kind, key))
const states = (report, key) => rowsFor(report, key).map(row => row?.state)
const roleRow = (role, key) => `tr[data-kind="browser-${role}"][data-key="${key}"][data-source="trusted"]`

// 先确认普通窗口完成当前来源观测，不能把上次的缓存报告误认成活跃会话。
async function normal(context, round) {
  context.start()
  const page = await context.pageAt(round)
  await context.maintenance(page)
  assert.equal(await page.run('window.ssmt4Desktop.recovery'), false, '必须在占用原档案的普通窗口内完成')
  await until(async () => {
    const report = await context.status()
    return report.sessionId && states(report, hash('file://'))[0] === 'consistent'
  }, '当前窗口的真实书签已读')
  return page
}

async function checkSource(page, selector, outcome) {
  await page.click(selector)
  await visibleText(page, `${result}[data-outcome="${outcome}"]`, `普通窗口返回 ${outcome}`)
}

async function queueUnrelated(page, context) {
  const original = await readFile(context.global, 'utf8')
  const outside = editConfig(original,
    { home_game_ids: 'alpha', home_game_selected: 'alpha' },
    { home_game_ids: 'beta', home_game_selected: 'beta' })
  // 首页差异故意不对应任何浏览器键，后续核对不应碰它。
  await writeFile(context.global, outside).catch(cause => { throw new Error('无法设置独立于浏览器来源的首页差异', { cause }) })
  await page.click('#metadata-check')
  const report = await until(async () => {
    const current = await context.status()
    return current.items.some(row => row.kind === 'config-home-games' && row.state === 'changed') && current
  }, '登记无关的首页差异')
  // 先拿当前报告 ID 入队，之后才能对比是否被来源核对消费。
  const item = report.items.find(row => row.kind === 'config-home-games' && row.source === 'trusted')
  context.nativeCommand(['ui-metadata', 'plan'], { reportId: report.reportId, items: [{ id: item.id, action: 'restore' }] })
  assert.equal((await context.status()).planProgress.phase, 'queued')
  return { original, outside }
}

async function proveRounds(context, origin) {
  const { home, env, quit, status, nativeCommand } = context
  const key = hash(origin), data = join(home, '.SSMT4-Linux')
  const { index, browser, profile, initial } = seedBrowserArchive({ ...context, data }, origin, browserProfileRecords)
  const readIndex = databaseReader(index, { bigInts: false })
  const heads = () => readIndex('SELECT kind, current, previous, generation FROM heads WHERE key=? ORDER BY kind', key)
  const steps = () => readIndex('SELECT * FROM steps ORDER BY ordinal')
  const button = `[data-browser-source-group] [data-browser-source-check="${key}"]`
  const detail = `${roleRow('bookmarks', key)} [data-browser-source-check="${key}"]`
  // 除了字节和可信头，也验证没有用副本替换原档案。
  const readOnly = await identity(profile)
  const offlineRuns = () => readFile(join(env.HOME, 'offline-runs'), 'utf8')
  const baseline = await normal(context, 1)
  // 必须由真实会话登记独立的历史来源，不能用当前 file 来源的数据冒充。
  const id = (await status()).sessionId
  const stored = nativeCommand(['ui-metadata', 'browser-observe', id, origin, 'start'], initial)
  assert.deepEqual(states(stored, key), ['consistent', 'consistent'])
  const trusted = heads()
  assert.equal(trusted.length, 2)
  await quit(baseline)

  const first = await normal(context, 2)
  await visibleText(first, button, '普通窗口对同一历史来源提供核对')
  // 一个来源有两个可信角色：汇总只提供一次核对，逐项仍可定位该来源。
  assert.equal(await first.run(`document.querySelectorAll('${button}').length`), 1)
  assert.equal(await first.run(`document.querySelectorAll('.issue-item[data-key="${key}"]').length`), 0,
    '尚未读取同一来源不应拆成两条异常')
  assert.deepEqual(states(await status(), key), ['runtime-pending', 'runtime-pending'])
  assert.equal(await first.run(`document.querySelectorAll('tr[data-key="${key}"] [data-browser-source-check="${key}"]').length`), 2)
  const beforeCheck = await offlineRuns()
  {
    // 暂移档案触发真实不可用；退出作用域后要继续用原档案做下一轮。
    await using restoreProfile = await parkProfile(profile, join(home, 'original-profile'))
    await checkSource(first, button, 'unavailable')
    assert.equal((await status()).pending, false)
  }
  assert.deepEqual(heads(), trusted)
  // 修复确认只能读取来源；一致时应清掉提醒且不启动离线工具。
  await first.click('#metadata-safe-repair')
  await first.click('#metadata-confirmation:modal #metadata-confirm')
  await visibleText(first, `${result}[data-outcome="checked"]`, '安全修复直接完成当前来源的只读核对')
  assert.deepEqual(states(await status(), key), ['consistent', 'consistent'])
  assert.equal(await first.run(`document.querySelector('${button}') !== null`), false)
  assert.equal(await offlineRuns(), beforeCheck, '不能尝试用第二个 Chromium 进程抢占正在使用的档案')
  assert.deepEqual(await identity(profile), readOnly)
  await quit(first)
  // 释放在线档案锁后才用独立 Chromium 回读未改的业务记录。
  assert.deepEqual(browser(null), initial)

  // 只修改已登记来源的书签，Mod 偏好作为同来源未变对照。
  const before = initial.records.bookmarks
  const after = { ...before, links: before.links.map(link => ({ ...link, name: `Changed ${link.name}` })) }
  const actual = browser({ role: 'bookmarks', before, after })
  const next = await normal(context, 3)
  // 两套操作并行存在的证据是实际持久化 steps，不仅是页面提示。
  const { original, outside } = await queueUnrelated(next, context)
  const queued = steps()
  assert.equal(queued.length, 1)
  // 即使没有任何服务器在提供历史页面，明细里的按钮也必须读取该来源自己的存储。
  await visibleText(next, button, '重启后来源仍可核对')
  if (!await next.run(`document.querySelector('${detail}')?.checkVisibility()`)) await next.click('#metadata-toggle-groups')
  await checkSource(next, detail, 'checked')
  const changed = await status()
  assert.deepEqual(states(changed, key), ['changed', 'consistent'])
  assert.deepEqual([...rowsFor(changed, key)[0].actions].sort(), ['accept', 'restore'])
  assert.equal(changed.planProgress.phase, 'queued')
  assert.deepEqual(steps(), queued)
  assert.deepEqual(heads(), trusted)
  const survivingConfig = await readFile(context.global, 'utf8')
  assert.equal(survivingConfig, outside)
  assert.deepEqual(await identity(profile), readOnly)
  nativeCommand(['ui-metadata', 'cancel'])
  // 先取消无关待办才还原测试配置，最后一轮只应有书签计划。
  await writeFile(context.global, original).catch(cause => { throw new Error('无法放回场景原始首页配置', { cause }) })
  await quit(next)
  assert.deepEqual(browser(null), actual)

  await restoreBookmarks(context, { key, button, browser, initial, heads, trusted })
}

async function restoreBookmarks(context, { key, button, browser, initial, heads, trusted }) {
  const { status, quit } = context

  // 普通会话没有核对时，不得把上次已知差异冒充一致；重新确认后必须能真还原。
  const last = await normal(context, 4)
  let view = await status()
  assert.notEqual(states(view, key)[0], 'consistent')
  if (states(view, key)[0] === 'runtime-pending') {
    assert.equal(rowsFor(view, key)[0].reason, 'dataRecovery.reason.browserSourceRecheck', '不得丢弃上轮确实读到的外部变更')
    assert.deepEqual(rowsFor(view, key)[0].actions, [], '上轮的读数不能直接授权本次覆盖')
  }
  if (states(view, key)[0] !== 'changed') await checkSource(last, button, 'checked')
  view = await status()
  assert.deepEqual(states(view, key), ['changed', 'consistent'])
  // 只通过真实明细、选择条和确认框授权恢复，不直接提交原生命令。
  const restore = `${roleRow('bookmarks', key)} label:has(input[value="restore"])`
  if (!await last.run(`document.querySelector('${restore}')?.checkVisibility()`)) await last.click('#metadata-toggle-groups')
  await last.click(restore)
  await last.click('.selection-bar .btn-primary')
  await last.click('#metadata-confirmation:modal #metadata-confirm')
  await until(async () => (await status()).planProgress?.phase === 'queued', '只有用户自己确认的书签进入恢复计划')
  await quit(last)
  // 关窗重启才允许发布；报告读回后还需独立检查持久档案与可信头。
  context.start()
  const finalPage = await context.pageAt(5)
  await until(async () => {
    const plan = (await status()).planProgress
    return plan?.phase === 'settled' && plan.items.length === 1 && plan.items[0].kind === 'browser-bookmarks' && plan.items[0].verified
  }, '重启后只回读并结算这一个来源的书签')
  await quit(finalPage)
  assert.deepEqual(browser(null), initial)
  assert.deepEqual(heads(), trusted)
}

export async function proveBrowserSourceCheck(first, context) {
  await context.enterNormal(first)
  await context.bookmark(first, true)
  context.nativeCommand(['ui-preferences', 'home-games', 'select', 'alpha'])
  // 首次会话确保当前来源已有真实书签，随后以普通窗口登录重试。
  await context.quit(first)
  let contacts = 0
  {
    await using listener = createServer(socket => { contacts++; socket.destroy() })
    // headless 专项有私有网络，复现实际开发来源；普通工作站不占用开发者的端口。
    const port = process.argv.includes('--gamescope-display') ? 3000 : 0
    await once(listener.listen(port, '127.0.0.1'), 'listening').catch(cause => {
      throw new Error(`无法绑定浏览器历史来源验证端口：${port}`, { cause })
    })
    await proveRounds(context, `http://127.0.0.1:${listener.address().port}`)
    assert.equal(contacts, 0, '核对来源不连接曾经运行开发服务的端口')
  }
  console.log('通过：普通窗口核对历史来源的书签和 Mod 偏好；档案不可用可重试，一致时清除提醒，仅真实差异可恢复。未访问历史站点、未消费无关待办；重启还原后已从 Chromium 原档案读回。')
}
