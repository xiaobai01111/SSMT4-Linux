import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { copyFile, lstat, mkdir, open, readFile, readdir } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { until } from '../common/desktop-probe-cdp.mjs'
import { assertFileBytes } from '../common/desktop-probe-files.mjs'
import { folderPicker } from './metadata-diagnostic-report.mjs'

const modal = '#diagnostic-report-dialog:modal'
const launchKind = 'game_launch_profiles'
const corruptReason = /NotADatabase|file is not a database/

function readRow(path, sql, ...params) {
  const db = new DatabaseSync(path, { readOnly: true })
  try { return db.prepare(sql).get(...params) } finally { db.close() }
}

async function fingerprint(path) {
  // lstat 排除用链接替换原件；摘要和 inode 分别记录字节与文件身份。
  const info = await lstat(path, { bigint: true })
  assert.ok(info.isFile(), `原件必须仍是普通文件：${basename(path)}`)
  return { identity: [info.dev, info.ino, info.size], digest: createHash('sha256').update(await readFile(path)).digest('hex') }
}

async function damage(path) {
  // 两次注入都在宿主退出后原地破坏 SQLite 文件头，不删除、调包或用空库代替。
  for (const suffix of ['-wal', '-journal']) await assert.rejects(lstat(path + suffix), { code: 'ENOENT' })
  const before = await fingerprint(path)
  const file = await open(path, 'r+')
  try {
    await file.write('INVALID SQLITE!!', 0)
    await file.sync()
  } finally { await file.close() }
  assert.throws(() => readRow(path, 'PRAGMA schema_version'), { errcode: 26 })
  const after = await fingerprint(path)
  assert.deepEqual(after.identity, before.identity)
  assert.notEqual(after.digest, before.digest)
  return after
}

async function protectedBaseline(directory, { db, index }, id) {
  await mkdir(directory, { mode: 0o700 }).catch(cause => {
    throw new Error('无法创建双库救援的独立保全目录', { cause })
  })
  const [business, recovery] = [db, index].map(path => join(directory, basename(path)))
  // 独立保全健康基线；在副本上读回真实游戏行及对应可信头，避免用人造空库做故障夹具。
  await Promise.all([copyFile(db, business), copyFile(index, recovery)])
  const row = readRow(business, 'SELECT profile FROM game_launch_profiles WHERE game_id=?', id)
  const head = readRow(recovery, 'SELECT current,generation FROM heads WHERE kind=? AND key=?', launchKind, id)
  const profile = JSON.parse(row?.profile)
  assert.equal(profile.info.displayName, `Recovered ${id}`)
  assert.ok(head?.current && head.generation > 0, '启动配置须有实际保护代次')
  return head.generation
}

function visibleText(page, selector, description) {
  return until(() => page.run(`(() => {
    const node = document.querySelector(${JSON.stringify(selector)})
    return node?.checkVisibility() && node.innerText.trim()
  })()`), description)
}

async function openRecovery(page, maintenance) {
  const entry = '#data-recovery-startup + button'
  const resource = 'dialog[open][aria-labelledby="resource-loss-title"] form button'
  // 跟随产品的实际入口；主库不可用时不依赖游戏列表、写入端点或直接设路由。
  const route = await until(() => page.run(`(() => {
    if (document.querySelector('#metadata-check')) return 'recovery'
    if (document.querySelector('${entry}')) return 'startup'
    if (document.querySelector('.titlebar__actions a[href$="/settings"]')) return 'settings'
  })()`), '异常处理入口')
  if (route === 'startup') {
    if (await page.run(`Boolean(document.querySelector('${resource}'))`)) await page.click(resource)
    await page.click(entry)
  } else if (route === 'settings') await maintenance(page)
  assert.deepEqual(await page.run('[window.ssmt4Desktop.databaseReady, window.ssmt4Desktop.startupIssue]'), [false, true])
}

async function assertFailure(page, kind) {
  const row = `tr[data-kind="${kind}"][data-source="trusted"]`
  assert.equal(await visibleText(page, `${row} .state-badge`, '可见的无法校验状态'), '无法校验')
  const reason = await visibleText(page, `${row} .detail-line--note`, '可见的 SQLite 损坏原因')
  assert.match(reason, corruptReason)
  return reason
}

async function preview(page) {
  await page.click('#diagnostic-report-preview')
  // 直接读可见预览的原文；导出比较也包含 JSON 末尾换行。
  return until(() => page.run(`(() => {
    const text = document.querySelector('${modal} #diagnostic-report-text')
    return text?.checkVisibility() && text.textContent
  })()`), '可见的诊断摘要预览')
}

async function exportReport(page, { env, folder }, expected) {
  // 原生选择器返回后，先要求真实的本地化回执，再核对它指向的文件。
  await page.click('#diagnostic-report-save')
  assert.match(await visibleText(page, `${modal} [role="status"]`, '保存进度'), /正在等待目录选择或保存完成/)
  await folderPicker(env, folder)
  const pattern = /已保存诊断摘要：(ssmt4-diagnostic-[0-9a-f-]{36}\.json)/
  const notice = await until(() => page.run(`Array.from(document.querySelectorAll('.app-feedback'))
    .find(node => node.checkVisibility() && node.innerText.includes('本地诊断摘要'))?.innerText`), '可见的本地保存回执')
  const files = await readdir(folder)
  // 目录只允许产生回执所列的一份摘要，不能留下额外的原始数据。
  const evidence = JSON.stringify({ notice, files })
  assert.match(notice, pattern, `未确认诊断导出：${evidence}`)
  const [, name] = pattern.exec(notice)
  assert.deepEqual(files, [name])
  const file = join(folder, name)
  await assertFileBytes(file, Buffer.from(expected), '磁盘正文必须与可见预览完全一致')
  assert.equal((await lstat(file)).mode & 0o777, 0o600)
}

async function settleBaseline(first, { nativeCommand, saveGameProfiles, start, pageAt, maintenance, quit, status }) {
  const settledPage = page => until(() => page.run('!!document.querySelector("#metadata-check:enabled")'), '本轮启动观测完成')
  await maintenance(first)
  await settledPage(first)
  const [{ id }] = saveGameProfiles()
  await quit(first)

  // 首次初始化与已有档案启动分开；只有已登记档案完成正常回读和关窗后才注入故障。
  start()
  const healthy = await pageAt(1)
  await maintenance(healthy)
  await settledPage(healthy)
  assert.deepEqual(await healthy.run('[window.ssmt4Desktop.databaseReady, window.ssmt4Desktop.startupIssue]'), [true, false])
  assert.equal((await status()).mode, 'normal')
  await quit(healthy)
  assert.equal(nativeCommand(['ui-game-profile', 'read', id]).info.displayName, `Recovered ${id}`)
  assert.equal((await status()).clean, true, '注入故障前须已正常结算')
  return id
}

export async function proveDatabaseRescue(first, { home, env, db, nativeCommand, saveGameProfiles, start, pageAt, maintenance, quit, status }) {
  const id = await settleBaseline(first, { nativeCommand, saveGameProfiles, start, pageAt, maintenance, quit, status })
  const index = join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3')
  const priorGeneration = await protectedBaseline(join(home, 'protected baseline'), { db, index }, id)
  // 导出使用独立空目录，避免将保护副本误作报告或目录中的额外输出。
  const folder = join(home, 'report destination')
  await mkdir(folder, { mode: 0o700 }).catch(cause => {
    throw new Error('无法创建双库救援的私有报告目标目录', { cause })
  })

  const business = await damage(db)
  start()
  const single = await pageAt(2)
  await openRecovery(single, maintenance)
  assert.match(await assertFailure(single, 'database'), /ssmt4\.sqlite3/)
  assert.deepEqual(await fingerprint(db), business, '仅业务库损坏：开窗不能替换原件')
  // 第一轮靠健康索引中的实际检查统计区分主库故障与恢复库失联。
  const singleReport = JSON.parse(await preview(single)).receipt
  assert.equal(singleReport.status, 'saved', '业务库故障不应使健康恢复索引上的回执不可读')
  assert.ok(singleReport.counts.some(row => row.category === 'database' && row.state === 'unavailable' && row.count > 0))
  // 第一轮只看预览不导出，为双库场景保留空的目标目录。
  await single.click('#diagnostic-report-cancel')
  await quit(single)
  assert.deepEqual(await fingerprint(db), business, '仅业务库损坏：退出后仍须保留原件')
  const trusted = (await status()).items.find(row => row.kind === launchKind && row.key === id && row.source === 'trusted')
  assert.equal(trusted?.generation, priorGeneration)
  // 第二轮在同一业务库故障上叠加索引损坏，分别留存两份证据。

  const recovery = await damage(index)
  const unchanged = async stage => {
    assert.deepEqual(await fingerprint(db), business, `${stage}：不能改写或替换业务库`)
    assert.deepEqual(await fingerprint(index), recovery, `${stage}：不能改写或替换恢复索引`)
  }
  start()
  const dual = await pageAt(3)
  await openRecovery(dual, maintenance)
  // 两库都损坏时即便打开了诊断页，也不能创建恢复计划。
  await assertFailure(dual, 'metadata')
  await unchanged('双库损坏后开窗')
  // 诊断摘要可用不等于数据库可修复；独立读取宿主报告确认没有计划或成功回执。
  const report = await status()
  assert.deepEqual([report.mode, report.clean, report.pending, report.planProgress, report.rebuiltAt, report.browserProfileRebuiltAt],
    ['recovery', null, false, null, null, null], '不得把无法检查的现场报为干净、一致或已经重建')
  assert.deepEqual(report.items.find(item => item.id === 'repository')?.actions, [])
  assert.equal(await dual.run('!!document.querySelector("#metadata-rebuild-preview, #metadata-rebuild-receipt")'), false)
  const text = await preview(dual)
  // 不可用摘要只携带固定版本和状态，不附带原始 SQLite 报错。
  const summary = JSON.parse(text)
  assert.deepEqual(summary, { schemaVersion: 1, receipt: { status: 'unavailable' } }, '摘要不得泄露路径、游戏数据或原始报错')
  assert.match(await visibleText(dual, `${modal} #diagnostic-report-receipt`, '无法读取回执的限制提示'), /目前不能据此判断数据是否正常/)
  // 即使保存失败，仍核对操作和正常关窗后的原件，然后原样报告失败。
  const exportError = await exportReport(dual, { env, folder }, text).catch(error => error)
  await unchanged('双库损坏后导出')
  await quit(dual)
  // 仅关闭窗口也可能触发产品写入，须在关闭后再比对两份原件。
  await unchanged('双库损坏后退出')
  if (exportError) throw exportError
  console.log('通过：业务库单独损坏时仍可查看已有回执；双库损坏时可导出不可核验的脱敏诊断。两份原件的身份与字节均保留，未验证数据恢复。')
}
