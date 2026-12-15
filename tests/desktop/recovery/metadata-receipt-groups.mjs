import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { until } from '../common/desktop-probe-cdp.mjs'

function usingDb(path, readOnly, use) {
  const connection = new DatabaseSync(path, { readOnly })
  try { return use(connection) } finally { connection.close() }
}

const selector = key => `tr[data-kind="game_launch_profiles"][data-source="trusted"][data-key="${key}"]`
async function showRow(page, key) {
  const row = selector(key)
  // 从实际行向上找折叠控件，而不是依赖特定业务分组的标题或语言。
  for (const attr of ['data-recovery-group', 'data-recovery-kind']) {
    const group = await until(() => page.run(`document.querySelector('${row}')?.closest('[${attr}]')?.getAttribute('${attr}')`), '包含该游戏的恢复分组')
    const button = `[${attr}="${group}"] > button`
    if (await page.run(`document.querySelector('${button}').getAttribute('aria-expanded') === 'false'`)) await page.click(button)
  }
  return row
}

export async function proveReceiptGroups(first, { home, env, db, saveGameProfiles, maintenance, quit, start, pageAt, status }) {
  await maintenance(first)
  const [{ id: changed }, { id: kept }] = saveGameProfiles()
  const index = join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3')
  const cli = (args, input) => spawnSync(env.SSMT4_HOST_BINARY, args, { env, cwd: home, encoding: 'utf8', input: JSON.stringify(input) })
  const profile = key => usingDb(db, true, c => c.prepare('SELECT profile FROM game_launch_profiles WHERE game_id=?').get(key)?.profile)
  const receiptCount = () => usingDb(index, true, c => c.prepare("SELECT count(*) AS n FROM receipts WHERE kind='game_launch_profiles'").get().n)
  const head = key => usingDb(index, true, c => c.prepare("SELECT current,generation FROM heads WHERE kind='game_launch_profiles' AND key=?").get(key))
  // 保留真实业务 COMMIT，只让临时恢复库拒绝最后结算。
  usingDb(index, false, c => c.exec("CREATE TRIGGER refuse_finish BEFORE DELETE ON receipts WHEN OLD.kind='game_launch_profiles' BEGIN SELECT RAISE(ABORT,'fixture'); END"))
  const failed = cli(['ui-game-profile', 'save', changed], { info: { displayName: 'Committed B' } })
  assert.equal(failed.status, 1, failed.stderr)
  usingDb(index, false, c => c.exec('DROP TRIGGER refuse_finish'))
  await first.click('#metadata-check')
  await until(async () => (await status()).items.some(i => i.key === changed && i.receiptState === 'awaitingCheck'), '新保存的业务值等待独占核对')
  const waiting = await showRow(first, changed)
  await until(() => first.run(`document.querySelector('#metadata-receipt-awaiting-check')?.innerText.includes('退出') && !document.querySelector('${waiting} input')`), '中文等待提示且没有覆盖动作')
  // 页面等待的是恢复点核对，业务提交并不是未保存。
  assert.equal(receiptCount(), 1)
  const committed = JSON.parse(profile(changed))
  assert.equal(committed.info.displayName, 'Committed B')
  await quit(first)
  // 正常关窗会独占结算上一笔回执；混合组从这份干净基线另行构造。
  assert.equal(receiptCount(), 0)
  const before = head(kept), keptBytes = profile(kept), changedBytes = profile(changed)

  assert.equal(cli(['ui-preferences', 'language', 'en']).status, 0)
  // 导入兼容夹具中的一次双成员删除意图，故意只让一个成员到达后态。
  usingDb(index, false, c => assert.equal(c.prepare(`INSERT INTO receipts(id,kind,key,before,after)
    SELECT 'mixed-fixture',kind,key,current,NULL FROM heads WHERE kind='game_launch_profiles' AND key IN (?,?)`).run(changed, kept).changes, 2))
  usingDb(db, false, c => assert.equal(c.prepare('DELETE FROM game_launch_profiles WHERE game_id=?').run(changed).changes, 1))
  start()
  const second = await pageAt(1)
  await maintenance(second)
  const missingRow = await showRow(second, changed), unchangedRow = await showRow(second, kept)
  const choose = async () => {
    // 已消失的成员不能脱离同组仍在后端的成员单独处理。
    await second.click(`${missingRow} label:has(input[value="restore"])`)
    assert.equal(await second.run("document.querySelector('#metadata-plan').disabled"), true)
    assert.equal(await second.run("document.querySelector('#metadata-receipt-incomplete')?.checkVisibility()"), true)
    await second.click(`${unchangedRow} label:has(input[value="keep"])`)
    await second.click('#metadata-plan')
    await until(() => second.run("/keep/i.test(document.querySelector('#metadata-confirmation:modal')?.innerText ?? '')"), '英文确认框区分保留和还原')
    await second.click('#metadata-confirm')
    await until(async () => (await status()).pending, '整组决定已保存')
  }
  // 第一次接受选择再取消，既不丢回执也不恢复任一游戏。
  await choose()
  await second.click('#metadata-cancel')
  await until(async () => !(await status()).pending, '取消后计划已撤销')
  assert.equal(receiptCount(), 2)
  assert.equal(profile(changed), undefined)
  assert.equal(profile(kept), keptBytes)
  // 真正续作由新窗口回读，未改变的成员必须保持其可信代次。
  await choose()
  await second.click('#metadata-restart'); await second.click('#metadata-confirm')
  const third = await pageAt(2)
  await maintenance(third)
  await until(async () => !(await status()).pending && receiptCount() === 0, '重启后整组业务回读和结算成功')
  const restored = JSON.parse(profile(changed)), expected = JSON.parse(changedBytes)
  assert.deepEqual(restored, expected)
  assert.equal(profile(kept), keptBytes)
  assert.deepEqual(head(kept), before)
  await quit(third)
  console.log('通过：中文等待提示不允许回退；英文整组确认、取消及重启已验证，保留项原文和代次不变。')
}
