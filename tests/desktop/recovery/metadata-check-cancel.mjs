import assert from 'node:assert/strict'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { until } from '../common/desktop-probe-cdp.mjs'
import { editConfig } from '../common/desktop-probe-files.mjs'

export async function proveCheckCancel(page, { home, global, nativeCommand, maintenance, quit }) {
  await maintenance(page)
  const index = new DatabaseSync(join(home, '.SSMT4-Linux', 'Metadata', 'index.sqlite3'), { timeout: 3000 })
  const head = () => index.prepare("SELECT current,previous,generation,result FROM heads WHERE kind='config-home-games' AND key='global'").get()
  const cached = () => index.prepare("SELECT value FROM state WHERE name='report'").get().value
  try {
    const [a, b] = nativeCommand(['resource-update', 'games']).slice(0, 2).map(g => g.id)
    nativeCommand(['ui-preferences', 'home-games', 'select', a]); nativeCommand(['ui-preferences', 'home-games', 'select', b])
    // 已提交基线含两代可信版本，取消不得改变任一代或缓存报告。
    await page.click('#metadata-check:enabled')
    await until(() => page.run('!!document.querySelector("#metadata-check:enabled")'), '第一次手工检查完成')
    const saved = head(), previous = cached(), bytes = await readFile(global, 'utf8')
    const change = editConfig(bytes, { home_game_selected: b }, { home_game_selected: a })
    assert.notEqual(change, bytes); await writeFile(global, change)
    // 真正的浏览器观测必须等候索引写者。用户取消后才释放测试事务，不估算扫描耗时。
    index.exec('BEGIN IMMEDIATE')
    try {
      await page.click('#metadata-check:enabled'); await page.click('#metadata-cancel-check:enabled')
    } finally { index.exec('ROLLBACK') }
    // 页面收到取消回执后才检查分离的索引与磁盘证据。
    await until(() => page.run('document.querySelector("#metadata-check-cancelled")?.checkVisibility()'), '后端已停止的页面回执')
    assert.equal(cached(), previous); assert.deepEqual(head(), saved)
    assert.equal(await readFile(global, 'utf8'), change)
    await page.click('#settings-menu-general a[href*="section=general"]')
    await page.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
    await until(() => page.run('!!document.querySelector("#metadata-check:enabled")'), '重新打开检查页')
    // 离开再回到设置页，排除断言只读到仍驻留的界面状态。
    assert.equal(cached(), previous)
    await page.click('#metadata-check:enabled')
    await until(() => head().result === 'changed', '新检查实际提交配置差异')
    assert.notEqual(cached(), previous)
    assert.deepEqual(head(), { ...saved, result: 'changed', __proto__: null })
    assert.equal(await readFile(global, 'utf8'), change)
  } finally { index.close() }
  await quit(page)
  console.log('通过：取消实际检查不发布新报告，不改变现场或可信版本；重新检查后才看到新的差异。')
}
