import assert from 'node:assert/strict'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { until } from '../common/desktop-probe-cdp.mjs'
import { editConfig } from '../common/desktop-probe-files.mjs'

const visibleText = (page, selector) => page.run(`document.querySelector(${JSON.stringify(selector)})?.innerText?.trim()`)

export async function proveSafeRepair(page, { config, global, home, nativeCommand, quit }) {
  await until(() => page.run('!!document.querySelector(\'.titlebar__actions a[href$="/settings"]\')'), '正常设置入口')
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
  await until(() => page.run('!!document.querySelector("#metadata-safe-repair:enabled")'), '初始校验完成')

  const [game, other] = nativeCommand(['resource-update', 'games']).slice(0, 2).map(({ id }) => id)
  nativeCommand(['ui-preferences', 'home-games', 'select', game])
  nativeCommand(['ui-preferences', 'home-games', 'select', other])
  // 两次原生保存建立可信代次，随后手改活动配置不能成为新可信版本。
  nativeCommand(['ui-game-profile', 'save', game], { info: { displayName: 'Safe repair fixture' } })
  const selected = await readFile(global, 'utf8')
  const edited = editConfig(selected, { home_game_selected: other }, { home_game_selected: game })
  assert.notEqual(edited, selected)
  // 手改的是现有文件；检查差异并不授权把活动设置写回可信版本。
  await writeFile(global, edited).catch(cause => {
    throw new Error('无法为安全修复探针写入隔离的外部编辑', { cause })
  })

  const db = new DatabaseSync(join(config, 'ssmt4.sqlite3'), { timeout: 3000 })
  const index = new DatabaseSync(join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3'), { timeout: 3000 })
  // 校验结果可重算，内容地址和代次则必须逐行保持不变。
  const headResults = () => index.prepare('SELECT kind,key,result FROM heads ORDER BY kind,key').all()
  const authority = () => index.prepare('SELECT kind,key,format,current,previous,generation FROM heads ORDER BY kind,key').all()
  const cached = () => index.prepare("SELECT value FROM state WHERE name='report'").get().value
  const profile = () => db.prepare('SELECT profile FROM game_launch_profiles WHERE game_id=?').get(game)
  try {
    // 模拟外部编辑、没有删除凭据的消失，以及并存的派生数据损坏。
    assert.equal(db.prepare('DELETE FROM game_launch_profiles WHERE game_id=?').run(game).changes, 1)
    index.prepare("UPDATE state SET value='{' WHERE name='report'").run()
    index.prepare("UPDATE heads SET result='outdated' WHERE kind='layout' AND key='active'").run()
    const before = authority(), unchecked = headResults()
    const repair = '#metadata-safe-repair', receipt = '#metadata-safe-repair-result'
    // 先取消以区分打开预览与真正重建派生数据。
    await page.click(repair)
    await until(async () => /不会修改或删除文件|will not change or delete your files/i.test(await visibleText(page, '#metadata-confirmation:modal #metadata-confirm-help')), '只修复校验结果的确认范围')
    await page.click('#metadata-confirm-back')
    assert.equal(cached(), '{')
    assert.deepEqual(headResults(), unchecked)
    await page.click(repair)
    await page.click('#metadata-confirm')
    const repaired = await until(async () => {
      const text = await visibleText(page, receipt)
      return /已修复并核实|repaired and verified/i.test(text) && text
    }, '真实回读的安全修复回执')
    assert.match(repaired, /仍需处理的差异|differences that still need attention/i)
    // 报告保留待处理差异，不把已扫描误报成已恢复。
    const state = async (kind, key) => visibleText(page, `tr[data-kind="${kind}"][data-source="trusted"][data-key="${key}"] .state-badge`)
    assert.match(await state('config-home-games', 'global'), /与可信副本不同|Differs from the trusted copy/i)
    assert.match(await state('game_launch_profiles', game), /缺失|Missing/i)

    const saved = JSON.parse(cached())
    const result = (kind, key) => headResults().find(row => row.kind === kind && row.key === key).result
    assert.equal(result('layout', 'active'), 'consistent')
    assert.equal(result('config-home-games', 'global'), 'changed')
    assert.equal(result('game_launch_profiles', game), 'missing')
    // 验证可信头、活动文件和业务库均未发布恢复操作。
    assert.deepEqual(authority(), before)
    assert.equal(await readFile(global, 'utf8'), edited)
    assert.equal(profile(), undefined)
    assert.equal(index.prepare('SELECT count(*) AS n FROM steps').get().n, 0)
    assert.equal(nativeCommand(['ui-metadata', 'status']).pending, false)
    assert.equal(await page.run('document.querySelector("#metadata-plan").disabled'), true)

    // 对同一状态再次运行应给出明确的无变更回执。
    await page.click(repair)
    await page.click('#metadata-confirm')
    await until(async () => /无需修改|No changes were needed/i.test(await visibleText(page, receipt)), '再次操作说明无需修改')
    assert.deepEqual(JSON.parse(cached()), saved)
  } finally {
    index.close()
    db.close()
  }
  await quit(page)
  console.log('通过：安全修复仅重建校验结果，回读确认合法编辑和未知消失仍需处理，未产生恢复待办。')
}
