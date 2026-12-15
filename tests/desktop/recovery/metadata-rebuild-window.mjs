import assert from 'node:assert/strict'
import { lstat, mkdir, readdir, rename, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { capture, until } from '../common/desktop-probe-cdp.mjs'

async function archiveFixture({ home, config, db }) {
  // 保全真实、干净关闭的 SQLite 文件组，仅让临时 HOME 的活动位置缺失。
  const original = join(home, 'rebuild-original')
  try {
    await mkdir(original, { mode: 0o700 })
    const before = await stat(db)
    // WAL、SHM 或回滚日志可能不存在；只移动这一次数据库真正留下的同组文件。
    for (const file of await readdir(config)) {
      if (/^ssmt4\.sqlite3(?:-wal|-shm|-journal)?$/.test(file)) await rename(join(config, file), join(original, file))
    }
    return { original, before }
  } catch (cause) {
    throw new Error('无法在临时 HOME 保全 SQLite 夹具', { cause })
  }
}

export async function proveRebuild(context) {
  const { db, saveGameProfiles, start, pageAt, maintenance, status, enterNormal, bookmark, quit,
    images: [previewImage, confirmImage, receiptImage] } = context
  const [selected, unselected] = saveGameProfiles()
  const { original, before } = await archiveFixture(context)

  // 即使业务库丢失也先进入正常界面；只能在异常处理页显式确认重建。
  start()
  const recovery = await pageAt(1)
  await maintenance(recovery)
  const preview = (await status()).rebuild
  const item = preview.items.find(row => row.kind === 'game_launch_profiles' && row.key === selected.id)
  const number = preview.items.indexOf(item) + 1
  const skipped = preview.items.findIndex(row => row.kind === 'game_launch_profiles' && row.key === unselected.id) + 1
  assert.ok(item?.id)
  const selector = `#metadata-rebuild-preview input[type=checkbox][value="${item.id}"]`
  await recovery.click(selector)
  // 选择项的号码必须与正式回执一致；无来源的项目仍列出且不能恢复。
  const control = JSON.stringify(selector)
  assert.equal(await recovery.run(`document.querySelector(${control}).closest('tr').dataset.number`), String(number))
  assert.equal(await recovery.run('Boolean(document.querySelector("#metadata-rebuild-preview [data-rebuild-status=unavailable]"))'), true)
  if (previewImage) await recovery.run('document.querySelector("#metadata-rebuild-preview").scrollIntoView({block:"start"})')
  await capture(recovery, previewImage)

  await recovery.click('#metadata-rebuild')
  await until(() => recovery.run('Boolean(document.querySelector("#metadata-confirmation[open]"))'), '重建确认框')
  assert.equal((await status()).pending, false)
  await capture(recovery, confirmImage)
  await recovery.click('#metadata-confirm')
  // 发布只发生在监督重启期间；预览、保存、取消都不得创建活动库。
  await until(async () => (await status()).pending, '已保存的重建待办')
  assert.equal((await status()).rebuiltAt ?? null, null)
  assert.equal((await status()).databaseRebuildReceipt ?? null, null)
  assert.equal(await recovery.run('Boolean(document.querySelector("#metadata-rebuild-receipt"))'), false)
  await assert.rejects(lstat(db), { code: 'ENOENT' })
  await recovery.click('#metadata-cancel')
  await until(async () => !(await status()).pending, '已取消重建待办')

  await recovery.click(selector)
  await recovery.click('#metadata-rebuild'); await recovery.click('#metadata-confirm')
  await recovery.click('#metadata-restart'); await recovery.click('#metadata-confirm')
  const rebuilt = await pageAt(2)
  await enterNormal(rebuilt)
  // 新窗口重读持久状态；没有发布回执时即使主库出现也不算成功。
  await rebuilt.click('.titlebar__actions a[href$="/settings"]')
  await rebuilt.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
  await until(() => rebuilt.run(`(() => {
    const receipt = document.querySelector('#metadata-rebuild-receipt');
    return receipt?.querySelector('[data-outcome=verified][data-number="${number}"]')?.checkVisibility()
      && receipt.querySelector('[data-outcome=notSelected][data-number="${skipped}"]')?.checkVisibility()
      && receipt.querySelector('[data-outcome=unavailable]')?.checkVisibility()
      && receipt.innerText.includes('已恢复并核验') && receipt.innerText.includes('未逐项恢复：未选');
  })()`), '可见的数据库回执区分已核验、未选和不可用')
  await capture(rebuilt, receiptImage)
  const published = await status()
  assert.equal(published.pending, false)
  assert.ok(Number.isSafeInteger(published.rebuiltAt))
  assert.deepEqual(published.databaseRebuildReceipt[number - 1], { number, kind: item.kind, outcome: 'verified' })
  assert.deepEqual(published.databaseRebuildReceipt[skipped - 1], { number: skipped, kind: item.kind, outcome: 'notSelected' })
  assert.doesNotMatch(await rebuilt.run('document.querySelector("#metadata-rebuild-receipt").innerText'), /Recovered/)
  // 用卷和 inode 验证活动库确实更换，且探针移开的原件未被覆盖。
  const after = await stat(db), retained = await stat(join(original, 'ssmt4.sqlite3'))
  assert.equal(after.dev, before.dev)
  assert.equal(retained.ino, before.ino)
  assert.notEqual(after.ino, before.ino)
  // 只从新库查询发布结果，不能让读回断言创建一个本不存在的数据库。
  const rebuiltDb = new DatabaseSync(db, { readOnly: true })
  try {
    const read = rebuiltDb.prepare("SELECT json_extract(profile,'$.info.displayName') AS name FROM game_launch_profiles WHERE game_id=?")
    assert.equal(read.get(selected.id)?.name, `Recovered ${selected.id}`)
    assert.equal(read.get(unselected.id), undefined)
  } finally {
    rebuiltDb.close()
  }
  await bookmark(rebuilt, false); await quit(rebuilt)
  // 关窗不能重签、清除或替换已经可见的回执。
  assert.equal((await status()).rebuiltAt, published.rebuiltAt)
  assert.deepEqual((await status()).databaseRebuildReceipt, published.databaseRebuildReceipt)
  console.log('通过：游戏配置按选择重建，未选项没有写入，原库保全且支持取消。')
}
