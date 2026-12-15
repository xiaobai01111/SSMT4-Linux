import assert from 'node:assert/strict'
import { once } from 'node:events'
import { readFile, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { translate } from '../../../src/shared/translate.ts'
import { until } from '../common/desktop-probe-cdp.mjs'
import { editConfig } from '../common/desktop-probe-files.mjs'
import { seedBrowserArchive } from './metadata-browser-archive.mjs'
import { browserProfileRecords } from './metadata-browser-profile.mjs'
import { identity, visibleText } from './metadata-previous-generation.mjs'
import { databaseReader, parkProfile, trusted } from './metadata-recovery-fixtures.mjs'

const offlineButton = '.exception-panel .issue-browser-offline'
const offlineRequired = 'dataRecovery.reason.browserOfflineRequired'

async function offlineOrigin() {
  // 让系统选地址，离线核对期间不留任何网页服务。
  await using listener = createServer().listen(0, '127.0.0.1')
  await once(listener, 'listening')
  return `http://127.0.0.1:${listener.address().port}`
}

async function prepareBrowser(context) {
  const origin = await offlineOrigin()
  return seedBrowserArchive(context, origin, { ...browserProfileRecords,
    'draft:preview': { formatVersion: 1, draft: { info: { displayName: 'Preview fixture' } } },
    'draft:game:fixture-game': { formatVersion: 1, draft: { launch: { migotoEnabled: false } } },
  })
}

export async function proveBrowserOffline(context, checkRestored) {
  const fixture = await prepareBrowser(context)
  const { home, global, start, pageAt, status, quit, nativeCommand } = context
  const { origin, initial, browser, profile, index, roles } = fixture
  start()
  const normal = await pageAt(1)
  await context.enterNormal(normal)
  // 读取 Chromium 前从重启后的业务库确认游戏登记已经结算。
  await checkRestored()
  const session = await until(async () => {
    const report = await status()
    return report.mode === 'normal' && report.sessionId
  }, '正式浏览器会话')
  // 只登记真实进程种入并读回的内容，不手工构造恢复库的可信头。
  const baseline = nativeCommand(['ui-metadata', 'browser-observe', session, origin, 'start'], initial)
  for (const [kind, key] of roles) assert.equal(trusted(baseline, kind, key)?.state, 'consistent')
  await quit(normal)

  // 只外改书签，其他三项作为一致对照。
  const before = initial.records.bookmarks
  const after = { ...before, links: before.links.map(link => ({ ...link, name: `Edited ${link.name}` })) }
  const live = browser({ role: 'bookmarks', before, after })
  assert.deepEqual(live.records.bookmarks, after)
  const readIndex = databaseReader(index)
  const heads = () => roles.map(role => readIndex('SELECT current, previous, generation FROM heads WHERE kind=? AND key=?', ...role))
  const trustedHeads = heads()
  const original = await identity(profile), parked = join(home, 'parked-electron')
  // 模拟先前已要求离线核对的来源，并暂时断开原档案，让真实监督者打开临时窗口。
  {
    using state = new DatabaseSync(index, { timeout: 2_000 })
    const saved = state.prepare('INSERT INTO state(name, value) VALUES (?, ?)').run('browserRecoveryOrigin', JSON.stringify(origin))
    assert.equal(saved.changes, 1, '原档案移开前已登记离线来源')
  }
  const page = await openOfflineWindow(context, profile, parked)

  // 排队一条无关的首页恢复；离线扫描只读档案，不应用或删除任何待办。
  const configured = await readFile(global, 'utf8')
  const edited = editConfig(configured,
    { home_game_ids: 'fixture-game', home_game_selected: 'fixture-game' },
    { home_game_ids: 'outside-fixture', home_game_selected: 'outside-fixture' })
  await writeFile(global, edited).catch(cause => { throw new Error('无法设置待隔离的首页配置差异', { cause }) })
  await page.click('#metadata-check')
  const pendingEvidence = await until(async () => {
    const report = await status()
    return trusted(report, 'config-home-games', 'global')?.state === 'changed'
      && roles.every(role => trusted(report, ...role)?.reason === offlineRequired) && report
  }, '待离线核对的四项真实浏览器证据')
  const title = translate('en', 'dataRecovery.browserOffline.title', { n: roles.length })
  assert.equal(await visibleText(page, '.exception-panel .issue-item:has(.issue-browser-offline) .issue-name', '合并的浏览器异常行'), title)
  const countOfflineButtons = `document.querySelectorAll(${JSON.stringify(offlineButton)}).length`
  assert.equal(await page.run(countOfflineButtons), 1)
  const config = trusted(pendingEvidence, 'config-home-games', 'global')
  nativeCommand(['ui-metadata', 'plan'], { reportId: pendingEvidence.reportId, items: [{ id: config.id, action: 'restore' }] })
  const steps = () => readIndex('SELECT * FROM steps ORDER BY ordinal')
  const queued = steps()
  assert.equal(queued.length, 1)
  assert.equal((await status()).planProgress.phase, 'queued')

  // 确认不是重新打开页面，回执必须出现在启动核对的临时窗口。
  await page.click(offlineButton)
  await visibleText(page, '#metadata-browser-offline-result[data-outcome="checked"]', '同一临时窗口的离线回执')
  assert.equal(await page.run(countOfflineButtons), 0)
  const report = await status()
  assert.deepEqual(roles.map(role => trusted(report, ...role)?.state), ['changed', 'consistent', 'consistent', 'consistent'])
  assert.equal(report.planProgress.phase, 'queued')
  // 状态回执与磁盘证据独立：核对既不能推进可信代次，也不能写配置。
  assert.deepEqual(steps(), queued)
  assert.deepEqual(heads(), trustedHeads)
  const survivingConfig = await readFile(global, 'utf8')
  assert.equal(survivingConfig, edited)
  assert.deepEqual(await identity(profile), original)
  await quit(page)
  // 等临时窗口退出后再由独立 Chromium 读取原档案。
  assert.deepEqual(browser(null), live)
}

async function openOfflineWindow({ start, pageAt, maintenance }, profile, parked) {
  // 一读到临时窗口就放回同一个档案，之后的按钮要真实读取原件。
  await using restoreProfile = await parkProfile(profile, parked)
  start()
  const page = await pageAt(2)
  await maintenance(page)
  assert.equal(await page.run('window.ssmt4Desktop.recovery'), true)
  return page
}
