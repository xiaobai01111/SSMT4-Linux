import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFile, open, readFile, rename, rm, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { until } from '../common/desktop-probe-cdp.mjs'

const fixture = fileURLToPath(new URL('../../../src-rust/tests/fixtures/database/startup_sidecar.py', import.meta.url))
const durable = ['', '-wal', '-journal']
// 热回滚日志在只读诊断中可能先报告无法回放，而不是主库页面损坏。
const databaseFailure = /ssmt4\.sqlite3: SQLite (?:NotADatabase|DatabaseCorrupt|ReadOnly)/

async function fingerprint(path) {
  try {
    const { dev, ino, size } = await stat(path, { bigint: true })
    return { dev, ino, size, digest: createHash('sha256').update(await readFile(path)).digest('hex') }
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
    return null
  }
}

// SHM 是可重建的索引，不含持久事务；记录缺失的日志以检出擅自新建。
async function group(db) {
  const [main, wal, journal] = await Promise.all(durable.map(suffix => fingerprint(db + suffix)))
  return { main, wal, journal }
}

async function damage(db, mode, env) {
  if (mode !== 'none') {
    execFileSync('python3', ['-IB', fixture, db, mode, 'damaged'], { env, stdio: 'inherit', timeout: 15_000 })
    return
  }
  // 无日志的负对照只破坏主库头，不经 SQLite 打开受损原件。
  const source = await open(db, 'r+')
  try {
    await source.write(Buffer.alloc(16, 0x41), 0, 16, 0)
    await source.sync()
  } finally { await source.close() }
}

async function openRecovery(page, maintenance) {
  // 窗口可能已在异常处理页；其余路径只用产品的实际导航。
  const entry = await until(() => page.run(`(() => {
    if (document.querySelector('#metadata-check')) return 'recovery'
    if (document.querySelector('#data-recovery-startup + button')) return 'issue'
    if (document.querySelector('.titlebar__actions a[href$="/settings"]')) return 'normal'
  })()`), '异常处理入口')
  if (entry === 'normal') await maintenance(page)
  if (entry === 'issue') {
    const resourcePrompt = await page.run('Boolean(document.querySelector(\'dialog[open][aria-labelledby="resource-loss-title"]\'))')
    if (resourcePrompt) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
    await page.click('#data-recovery-startup + button')
  }
}

async function rescue(page, maintenance, mode) {
  await openRecovery(page, maintenance)
  const view = await until(() => page.run(`(() => {
    const row = document.querySelector('tr[data-kind="database"][data-source="trusted"]')
    if (!row?.checkVisibility() || !document.querySelector('#metadata-check:enabled')) return
    const { databaseReady, startupIssue } = window.ssmt4Desktop
    return { databaseReady, startupIssue, state: row.querySelector('.state-cell')?.innerText.trim(),
      reason: row.querySelector('.detail-line--note')?.innerText.trim(),
      preview: document.querySelector('#metadata-rebuild-preview')?.checkVisibility(),
      receipt: !!document.querySelector('#metadata-plan-progress, #metadata-rebuild-receipt, #metadata-profile-receipt') }
  })()`), `${mode} 的可见数据库诊断`)
  // 页面须给出与该日志夹具一致的原生拒绝，不只显示通用启动错误。
  assert.deepEqual([view.databaseReady, view.startupIssue, view.preview, view.receipt], [false, true, true, false], mode)
  assert.match(view.state ?? '', /^(无法校验|Cannot verify)$/, mode)
  assert.match(view.reason ?? '', databaseFailure, mode)
  return view.reason
}

function profileGeneration(report, id) {
  return report.items.find(row => row.kind === 'game_launch_profiles' && row.key === id && row.source === 'trusted')?.generation
}

// 界面看到的拒绝原因要在独立原生回执中一致。
function assertReceipt(report, { reason, id, generation, mode }) {
  const row = report.items.find(item => item.kind === 'database' && item.source === 'trusted')
  assert.deepEqual([report.mode, row?.state, row?.reason], ['recovery', 'unavailable', reason], mode)
  assert.deepEqual([report.clean, report.pending, report.planProgress, report.rebuiltAt, report.browserProfileRebuiltAt],
    [false, false, null, null, null], `${mode} 不得宣告一致、排队或重建成功`)
  assert.equal(profileGeneration(report, id), generation, `${mode} 不得推进可信代次`)
}

export async function proveStartupSidecars(first, { db, env, saveGameProfiles, start, pageAt, maintenance, quit, status }) {
  await until(() => first.run('window.ssmt4Desktop?.databaseReady === true'), '已初始化的健康库')
  const [{ id }] = saveGameProfiles()
  await quit(first)
  // 关窗结算后的可信代次是各轮共用的独立负对照。
  const generation = profileGeneration(await status(), id)
  assert.ok(generation > 0, '夹具须有实际保存的启动配置恢复点')
  const original = await group(db)
  assert.ok(original.main?.size > 0n && !original.wal && !original.journal, '健康夹具必须已完成 SQLite 关闭')
  const baseline = join(env.HOME, 'startup-sidecars-baseline.sqlite3')
  await rename(db, baseline).catch(cause => {
    throw new Error('无法在私有 HOME 保留健康 SQLite 基线', { cause })
  })

  // 每轮独立恢复健康主库并派生新宿主，保留已绑定的档案目录身份。
  for (const [index, mode] of ['none', 'wal', 'journal'].entries()) {
    await Promise.all([...durable, '-shm'].map(suffix => rm(db + suffix, { force: true })))
    await copyFile(baseline, db)
    await damage(db, mode, env)
    // 比较损坏后、开窗后和关窗后；启动不能消费待回放日志。
    const before = await group(db)
    assert.ok(before.main && before.main.digest !== original.main.digest, `${mode} 夹具必须损坏主库`)
    assert.deepEqual([before.wal !== null, before.journal !== null], [mode === 'wal', mode === 'journal'], mode)
    // 有日志的夹具须带真实未回放事务，不能只预置一个同名文件。
    if (mode !== 'none') assert.ok(before[mode].size > 0n, `${mode} 必须含实际日志`)

    start()
    const page = await pageAt(index + 1)
    // 每轮都等当前窗口给出实际诊断，再读取原生回执。
    const reason = await rescue(page, maintenance, mode)
    assert.deepEqual(await group(db), before, `${mode} 开窗后必须保留原件字节和 inode`)
    await quit(page)
    assert.deepEqual(await group(db), before, `${mode} 关窗后必须保留原件字节和 inode`)
    assertReceipt(await status(), { reason, id, generation, mode })
  }
  console.log('通过：无日志、WAL 和回滚日志三种损坏现场在真实异常处理窗口开关前后均保留原件，未排队或重建。')
}
