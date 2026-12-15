import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync } from 'node:fs'
import { readFile, rename, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { capture, until } from '../common/desktop-probe-cdp.mjs'
import { seedGame } from '../logging/game-log-probe.mjs'

export async function proveDegradedDesktop({ home, env, start, pageAt, enterNormal, maintenance, quit, previewImage }) {
  const metadata = join(home, '.SSMT4-Linux', 'Metadata')
  await seedGame(env, '#!/bin/sh\nprintf "started\\n" > "$HOME/recovery-game-ran"\n')
  // 只移走隔离 HOME 的恢复库；保留已有 SQLite、启动配置和 Chromium 档案。
  try {
    await rename(metadata, join(home, 'original-metadata'))
  } catch (cause) { throw new Error('无法保全本次探针的恢复库', { cause }) }
  start()
  const page = await pageAt(1)
  // 救援入口应与可用的业务数据库共存，不应把整窗降为不可用。
  await enterNormal(page)
  assert.equal(await page.run('window.ssmt4Desktop.databaseReady && window.ssmt4Desktop.startupIssue'), true)
  // 从实际导航进入再返回首页，不从测试代码指定路由或模拟按钮事件。
  await page.click('.titlebar__actions a[href$="/library"]')
  await until(() => page.run('Boolean(document.querySelector(".library-grid li"))'), '真实游戏库条目')
  await page.click('.titlebar__nav a[href$="/"]')
  await page.click('.launch-bar__game[aria-label="gui-log-probe"]')
  await page.click('.launch-bar__download:not([aria-haspopup])')
  // 标记只能由成功运行的进程写出；可点击或已接收 IPC 都不代表游戏已启动。
  const ran = join(home, 'recovery-game-ran')
  await until(() => existsSync(ran), '健康游戏成功启动')
  const mark = await readFile(ran, 'utf8')
  assert.equal(mark, 'started\n')
  // 启动提示为单次自动关闭通知；若已收起则沿设置入口进入异常处理页。
  if (await page.run('Boolean(document.querySelector("#data-recovery-startup + button")?.checkVisibility())')) await page.click('#data-recovery-startup + button')
  else await maintenance(page)
  await until(() => page.run('Boolean(document.querySelector("[data-kind=metadata][data-source=trusted]"))'), '可浏览的恢复库诊断')
  // 到达诊断页后才截图；截图不代替对恢复库状态的检查。
  await capture(page, previewImage)
  // 在同一个没有恢复库的窗口核对原生构建号，不能依赖 Metadata 或已保存的 UI 值。
  await page.click('#settings-menu-maintenance a[href*="section=version-check"]')
  const build = execFileSync(env.SSMT4_HOST_BINARY, ['--version'], { env, encoding: 'utf8' }).trim()
  const label = await until(() => page.run('document.querySelector(".version .stat-desc")?.textContent?.trim()'), '设置页的实际构建指纹')
  assert.ok(label.endsWith(build), `版本页 ${label} 与运行构建 ${build} 不符`)
  await quit(page)
  await assert.rejects(stat(metadata), { code: 'ENOENT' })
  console.log('通过：恢复库缺失不阻塞首页、游戏库或实际游戏会话，原库未被重建。')
}

// 同一份临时库跨越原生写入、真实窗口和独立重建入口。下一版只向夹具追加旧程序不认识的数据。
export async function proveNewerDatabase(first, { home, db, nativeCommand, saveGameProfiles, start, pageAt, maintenance, quit, status }) {
  const [{ id }] = saveGameProfiles()
  await quit(first)
  const index = join(home, '.SSMT4-Linux/Metadata/index.sqlite3')
  const trusted = () => {
    const store = new DatabaseSync(index, { readOnly: true })
    try { return store.prepare("SELECT current,previous,generation FROM heads WHERE kind='game_launch_profiles' AND key=?").get(id) }
    finally { store.close() }
  }
  const head = trusted()
  assert.ok(head?.current, '须先有可供旧程序恢复的真实可信副本')
  // 提升版本、追加迁移记录和专有数据必须作为同一个提交出现。
  const fixture = new DatabaseSync(db)
  try {
    const { user_version: current } = fixture.prepare('PRAGMA user_version').get()
    assert.ok(Number.isSafeInteger(current) && current > 0)
    fixture.exec('PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE')
    fixture.prepare(`INSERT INTO refinery_schema_history(version,name,applied_on,checksum)
      SELECT version+1,'future_fixture',applied_on,checksum FROM refinery_schema_history WHERE version=?`).run(current)
    fixture.exec(`CREATE TABLE future_fixture(note TEXT NOT NULL) STRICT;
      INSERT INTO future_fixture VALUES ('must survive downgrade');
      PRAGMA user_version=${current + 1}; COMMIT`)
  } finally { fixture.close() }

  // 原库字节与文件身份分别验证内容完整性和未被重建替换。
  const original = await stat(db, { bigint: true })
  const digest = async () => createHash('sha256').update(await readFile(db)).digest('hex')
  const before = await digest()
  const newer = /数据库版本较新/
  const refused = error => error.status === 1 && newer.test(String(error.stderr))
  // 恢复库里已有候选也不能授权对较新业务库的降级写入。
  assert.throws(() => nativeCommand(['ui-game-profile', 'save', id], { info: { displayName: 'must not be saved' } }), refused)
  assert.equal(await digest(), before)

  start()
  const page = await pageAt(1)
  await maintenance(page)
  await page.click('#metadata-check')
  const reason = await until(() => page.run(`(() => {
    const reason = document.querySelector('#metadata-rebuild-preview [role=alert]')
    return reason?.checkVisibility() && document.querySelector('#metadata-check:enabled') && reason.innerText
  })()`), '新版数据的重建拒绝原因')
  assert.match(reason, newer)
  assert.match(reason, /请使用较新构建/)
  // 界面阻止重建只是第一层，原生入口直接调用也必须拒绝。
  assert.equal(await page.run('document.querySelector("#metadata-rebuild")?.disabled'), true)
  assert.equal(await page.run('window.ssmt4Desktop.databaseReady'), false)
  const report = nativeCommand(['ui-metadata', 'check'])
  assert.match(report.rebuild.blocker, newer)
  assert.equal(report.pending, false)
  const candidate = report.items.find(row => row.kind === 'game_launch_profiles' && row.key === id && row.source === 'trusted')
  assert.ok(candidate?.id)
  assert.throws(() => nativeCommand(['ui-metadata', 'rebuild'], { reportId: report.reportId, items: [candidate.id] }), refused)
  await quit(page)
  const result = await status(), after = await stat(db, { bigint: true })
  assert.equal(result.pending, false)
  assert.equal(result.rebuiltAt ?? null, null)
  assert.deepEqual([after.dev, after.ino], [original.dev, original.ino])
  assert.equal(await digest(), before, '包括新版专有数据在内的原库字节不能改变')
  assert.deepEqual(trusted(), head, '拒绝降级后不得推进或丢弃可信头')
  console.log('通过：较高版本库拒绝启动配置写入及重建，真实恢复窗口给出版本提示；原库身份、字节和可信记录均保留。')
}
