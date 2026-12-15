import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { open, readFile, readdir, stat, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { until } from '../common/desktop-probe-cdp.mjs'
import { configFields, editConfig } from '../common/desktop-probe-files.mjs'

const homeKind = 'config-home-games'
const secret = 'private-unusable-sources-fixture'
const homeRow = `tr[data-kind="${homeKind}"][data-key="global"]`
const trusted = `${homeRow}[data-source="trusted"]`
const schemaRow = 'tr[data-kind="database"][data-key="schema"][data-source="trusted"]'
const bookmarkKey = createHash('sha256').update('file://').digest('hex')
const badDatabase = /NotADatabase|file is not a database/

// 查询只读索引，不以观察操作补写缺失的信任记录。
function indexRows(path, sql, ...params) {
  const db = new DatabaseSync(path, { readOnly: true, timeout: 2_000 })
  try { return db.prepare(sql).all(...params).map(row => ({ ...row })) } finally { db.close() }
}

// 读取内容时同时绑定目录项身份，防止同名替换绕过保留断言。
async function fileState(path) {
  const { dev, ino } = await stat(path, { bigint: true })
  return { dev, ino, data: await readFile(path) }
}

function visible(page, selector) {
  return until(() => page.run(`(() => {
    const node = document.querySelector(${JSON.stringify(selector)})
    return node?.checkVisibility() && node.innerText.trim()
  })()`), selector)
}

async function recovery(page, maintenance) {
  const issue = '#data-recovery-startup + button'
  const entry = await until(() => page.run(`(() => {
    if (document.querySelector('#metadata-check')) return 'recovery'
    if (document.querySelector('${issue}')?.checkVisibility()) return 'startup'
    if (document.querySelector('.titlebar__actions a[href$="/settings"]')) return 'settings'
  })()`), '异常处理入口')
  const modal = 'dialog[open][aria-labelledby="resource-loss-title"] form button'
  if (await page.run(`Boolean(document.querySelector('${modal}'))`)) await page.click(modal)
  if (entry === 'startup') await page.click(issue)
  if (entry === 'settings') await maintenance(page)
}

function homeItems(report) {
  return report.items.filter(item => item.kind === homeKind && item.key === 'global')
}

async function proveNoCopies(context, files, head, { global, nativeCommand, maintenance, quit, start, pageAt, status }) {
  const backup = global.replace(/\.conf$/, '.bak')
  const old = files(head.previous), latest = files(head.current)
  const paths = [global, latest, old, backup]
  const good = await readFile(global, 'utf8')
  const readable = editConfig(good, { home_game_selected: 'beta' }, { home_game_selected: 'outside', api_token: secret })
  // 活动配置、两代可信对象及同名备份都先验证再损坏。
  await writeFile(backup, good, { mode: 0o600 }).catch(cause => {
    throw new Error('无法建立待损坏的首页备份基线', { cause })
  })
  const baseline = await Promise.all(paths.map(fileState))
  const malformed = `version=2\nhome_game_selected=outside\napi_token=${secret}\nincomplete`
  for (const [index, active] of [readable, malformed].entries()) {
    // 两个现场分别覆盖可读但未采信和真正不可读。
    if (index > 0) {
      // 两种故障都从同一组已验证来源开始，互不继承上轮现场或计划。
      await Promise.all(paths.map((path, n) => writeFile(path, baseline[n].data)))
      assert.deepEqual(await Promise.all(paths.map(fileState)), baseline)
      assert.equal(homeItems(nativeCommand(['ui-metadata', 'check']))[0]?.state, 'consistent')
    }
    // 先确认备份路径确实能够还原，再令所有来源都不可信。
    await writeFile(global, readable).catch(cause => {
      throw new Error('无法布置可读的外部首页设置', { cause })
    })
    assert.ok(homeItems(nativeCommand(['ui-metadata', 'check'])).some(item =>
      item.source === 'backup' && item.actions.includes('restore')), '注入前 .bak 必须实际可用')
    await Promise.all([active, 'damaged current', 'damaged previous', 'version=2\nincomplete'].map((data, n) => writeFile(paths[n], data)))
    const originals = await Promise.all(paths.map(fileState))
    // 原位注入只允许改变字节；把对象换成另一 inode 会改变恢复判据。
    assert.deepEqual(originals.map(({ dev, ino }) => [dev, ino]), baseline.map(({ dev, ino }) => [dev, ino]))
    const activeRead = () => nativeCommand(['ui-preferences', 'home-games'])
    if (index === 0) assert.deepEqual(activeRead(), { ids: ['alpha', 'beta', 'outside'], selected: 'outside' })
    else assert.throws(activeRead, /缺少等号/)

    // 窗口使用真实导航，不带着上一轮的恢复页和候选进入本轮。
    start()
    const window = await pageAt(index + 1)
    await recovery(window, maintenance)
    assert.match(await visible(window, `${trusted} .state-badge`), /Cannot verify|无法校验/)
    const guidance = await visible(window, `${trusted} .detail-line--note`)
    assert.match(guidance, /no verified recovery copy can be applied|没有可安全使用的恢复副本/)
    if (index === 0) {
      assert.match(guidance, /readable.*make a separate copy.*not been accepted as trusted|可读.*编辑前另存一份.*未被采信/)
    } else {
      assert.match(guidance, /damaged.*Keep the original file.*look for a separate backup.*Do not delete|已损坏.*保留原件.*另存且确认有效的备份.*不要删除原件/)
    }
    // 不可用项只提供操作建议，不显示私密值或任一接受方向。
    assert.equal(await window.run(`document.querySelectorAll('${homeRow}').length`), 1)
    assert.equal(await window.run(`Boolean(document.querySelector('${homeRow} input[value="restore"], ${homeRow} input[value="accept"], #metadata-full-backup, #metadata-plan:enabled'))`), false)
    assert.ok(!(await visible(window, trusted)).includes(secret))
    const report = await status()
    assert.deepEqual(homeItems(report).map(({ source, state, actions }) => ({ source, state, actions })), [
      { source: 'trusted', state: 'unavailable', actions: [] },
    ])
    assert.equal(report.pending, false)
    assert.equal(report.planProgress, null)
    // 退出也不能采信坏对象；同时验证文件和可信索引不变。
    await quit(window)
    assert.deepEqual(await Promise.all(paths.map(fileState)), originals)
    assert.deepEqual(context.head(homeKind, 'global'), head)
    assert.deepEqual(context.steps(), [])
    assert.ok(!(await readdir(dirname(global))).some(name => name.startsWith('.ssmt4-recovery-')))
  }
  // 第二组业务库故障不继承首页配置的故障。
  await Promise.all(paths.map((path, n) => writeFile(path, baseline[n].data)))
  assert.equal(homeItems(nativeCommand(['ui-metadata', 'check']))[0]?.state, 'consistent')
}

async function proveIsolation(context, object, { global, db, nativeCommand, maintenance, bookmark, quit, start, pageAt, status }) {
  // 使用可独立读取的业务设置确定数据库先前健康。
  assert.equal(nativeCommand(['ui-migoto', 'save'], { enabled: true }).enabled, true)
  const databaseKeys = [['database', 'schema'], ['migoto_global', '1']]
  const dbHeads = databaseKeys.map(pair => context.head(...pair))
  const protectedObjects = () => Promise.all(dbHeads.map(({ current }) => fileState(object(current))))
  const dbObjects = await protectedObjects()
  const original = await fileState(db)
  // 排除日志回放，精准构造活动业务库头损坏。
  assert.equal(original.data.subarray(0, 16).toString(), 'SQLite format 3\0')
  for (const suffix of ['-wal', '-journal']) await assert.rejects(stat(db + suffix), { code: 'ENOENT' })
  const file = await open(db, 'r+')
  try { assert.equal((await file.write(Buffer.alloc(16), 0, 16, 0)).bytesWritten, 16) } finally { await file.close() }
  const damaged = await fileState(db)
  assert.deepEqual([damaged.dev, damaged.ino, damaged.data.length], [original.dev, original.ino, original.data.length])
  assert.throws(() => nativeCommand(['ui-migoto', 'save'], { enabled: false }), badDatabase)
  // 原库、业务可信头和对应对象必须一起保持不变。
  const unchanged = async () => {
    assert.deepEqual(await fileState(db), damaged)
    assert.deepEqual(databaseKeys.map(pair => context.head(...pair)), dbHeads)
    assert.deepEqual(await protectedObjects(), dbObjects)
    assert.deepEqual(context.steps(), [])
  }
  await unchanged()

  start()
  const window = await pageAt(3)
  await recovery(window, maintenance)
  assert.deepEqual(await window.run('[window.ssmt4Desktop.databaseReady, window.ssmt4Desktop.recovery]'), [false, false])
  assert.match(await visible(window, `${schemaRow} .detail-line--note`), badDatabase)
  // 外观和 Chromium 不依赖业务 schema，应该仍能真正提交。
  await window.click('#settings-menu-general a[href*="section=general"]')
  await window.click('label:has(input[name="theme"][value="light"])')
  await until(async () => configFields(await readFile(global, 'utf8')).theme === 'light', '主库坏时仍实际保存外观')
  assert.equal(nativeCommand(['ui-preferences']).theme, 'light')
  await bookmark(window, true)
  // 等待浏览器保存生成实际可信对象，再从磁盘核对其投影。
  const accepted = await until(() => context.head('browser-bookmarks', bookmarkKey)?.current, '坏业务库不阻断 Chromium 收藏的可信提交')
  const bookmarkDocument = JSON.parse(await readFile(object(accepted), 'utf8'))
  assert.deepEqual(bookmarkDocument.links.map(({ name, url }) => ({ name, url })), [
    { name: 'Recovery fixture', url: 'https://example.org/recovery' },
  ])
  await quit(window)
  await unchanged()

  // 用重新派生的窗口确认设置确实持久化，而非仅保留了界面草稿。
  start()
  const reopened = await pageAt(4)
  await recovery(reopened, maintenance)
  assert.match(await visible(reopened, `${schemaRow} .detail-line--note`), badDatabase)
  await reopened.click('#settings-menu-general a[href*="section=general"]')
  await until(() => reopened.run('document.querySelector(\'input[name="theme"][value="light"]\')?.checked'), '重开后仍显示已保存的外观')
  await bookmark(reopened, false)
  const report = await status()
  assert.equal(report.pending, false)
  assert.equal(report.rebuiltAt ?? null, null)
  assert.equal(context.head('browser-bookmarks', bookmarkKey).current, accepted)
  await quit(reopened)
  await unchanged()
}

export async function proveSourcesIsolation(first, context) {
  const { home, nativeCommand, maintenance, quit } = context
  await maintenance(first)
  await quit(first)
  const index = join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3')
  const object = digest => join(dirname(index), 'objects', digest)
  const evidence = {
    head: (kind, key) => indexRows(index, 'SELECT current,previous,generation FROM heads WHERE kind=? AND key=?', kind, key)[0],
    steps: () => indexRows(index, 'SELECT kind,key,action,done FROM steps ORDER BY ordinal'),
  }
  // 通过独立原生命令建立基线，不能伪造可信头以跳过业务保存。
  nativeCommand(['ui-preferences', 'language', 'en'])
  nativeCommand(['ui-preferences', 'theme', 'dark'])
  for (const [verb, game] of [['select', 'alpha'], ['add', 'beta'], ['add', 'outside'], ['select', 'beta']]) {
    nativeCommand(['ui-preferences', 'home-games', verb, game])
  }
  const head = evidence.head(homeKind, 'global')
  assert.ok(head.generation > 1)
  assert.notEqual(head.current, head.previous)
  for (const digest of [head.current, head.previous]) {
    const bytes = await readFile(object(digest))
    assert.equal(createHash('sha256').update(bytes).digest('hex'), digest)
  }
  await proveNoCopies(evidence, object, head, context)
  await proveIsolation(evidence, object, context)
  console.log('通过：两种现场均无可用首页恢复副本，核对原件、两代可信头及无待办；独立业务库故障未阻止实际保存外观和 Chromium 收藏。')
}
