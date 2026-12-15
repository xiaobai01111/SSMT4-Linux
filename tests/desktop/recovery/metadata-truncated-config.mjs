import assert from 'node:assert/strict'
import { mkdir, readFile, readdir, stat, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { until } from '../common/desktop-probe-cdp.mjs'
import { assertTextFile, configFields, editConfig } from '../common/desktop-probe-files.mjs'

const dialog = '#metadata-confirmation:modal'
const damagedGame = 'version=2\ngame_id=sample\nquality=local\napi_token=private-game-marker\nunfinished'

async function recovery(page, maintenance) {
  // 应急入口和常规设置必须通向同一真实恢复页面。
  // 受限窗口可能已在恢复页；普通窗口从设置进入，不能要求先修好损坏的全局偏好。
  const entry = await until(() => page.run(`(() => {
    if (document.querySelector('#metadata-check')) return 'recovery'
    if (document.querySelector('#data-recovery-startup + button')) return 'issue'
    if (document.querySelector('.titlebar__actions a[href$="/settings"]')) return 'normal'
  })()`), '可用的异常处理入口')
  if (entry === 'normal') await maintenance(page)
  else if (entry === 'issue') await page.click('#data-recovery-startup + button')
}

async function text(page, selector) {
  return until(() => page.run(`(() => { const el=document.querySelector(${JSON.stringify(selector)}); return el?.checkVisibility() && el.innerText.trim() })()`), selector)
}

// 保存只能排队；分别核对重启前的原件和监督者新一轮发布。
async function queueAndRestart(page, status, bytesUnchanged) {
  await page.click(`${dialog} #metadata-confirm`)
  await until(async () => (await status()).planProgress?.phase === 'queued', '原生计划排队')
  await bytesUnchanged()
  await page.click('#metadata-restart')
  await page.click(`${dialog} #metadata-confirm`)
}

// 保全必须保留原 inode，不能用一份等字节的新文件充作原件。
async function retained(path, bytes, inode) {
  const dir = dirname(path), archived = (await readdir(dir)).filter(name => name.startsWith('.ssmt4-recovery-'))
  assert.equal(archived.length, 1)
  const original = join(dir, archived[0], path.slice(dir.length + 1))
  await assertTextFile(original, bytes)
  const identity = await stat(original, { bigint: true })
  assert.equal(identity.ino, inode)
}

async function prepareDamagedFiles(global) {
  // 全局和游戏文件各有可用备份；只有全局整文件允许带回私密设置。
  const original = editConfig(await readFile(global, 'utf8'), {}, { private_key: 'private-backup-marker' })
  const backup = join(dirname(global), 'global.bak'), games = join(dirname(global), 'games')
  const game = join(games, 'sample.conf'), gameBackup = join(games, 'sample.bak')
  const savedGame = 'version=2\ngame_id=sample\nquality=high\n'
  const damagedGlobal = 'version=2\ntheme=dark\nprivate_key=private-current-marker\nincomplet'
  try {
    await writeFile(backup, original, { mode: 0o600 })
    await mkdir(games, { recursive: true })
    await writeFile(game, damagedGame, { mode: 0o600 })
    await writeFile(gameBackup, savedGame, { mode: 0o600 })
    await writeFile(global, damagedGlobal)
    const globalInode = (await stat(global, { bigint: true })).ino, gameInode = (await stat(game, { bigint: true })).ino
    return { original, backup, game, gameBackup, savedGame, damagedGlobal, globalInode, gameInode }
  } catch (cause) {
    throw new Error('无法建立独立的全局及单游戏截断配置夹具', { cause })
  }
}

export async function proveTruncatedConfig(first, { global, nativeCommand, maintenance, quit, start, pageAt, status }) {
  await maintenance(first)
  // 关闭首窗后才由原生命令写入可信设置，避免与窗口保存竞争。
  await quit(first)
  nativeCommand(['ui-preferences', 'language', 'en'])
  nativeCommand(['ui-preferences', 'theme', 'light'])
  nativeCommand(['ui-preferences', 'home-games', 'select', 'saved'])
  const { original, backup, game, gameBackup, savedGame, damagedGlobal, globalInode, gameInode } = await prepareDamagedFiles(global)
  const untouched = async () => {
    await assertTextFile(global, damagedGlobal)
    await assertTextFile(game, damagedGame)
    await assertTextFile(backup, original)
  }
  start()
  const rescue = await pageAt(1)
  await recovery(rescue, maintenance)
  const full = 'tr[data-kind="config-home-games"][data-source="fullBackup"] #metadata-full-backup'
  // 预览必须明确整文件影响，但不应展示任一候选的私密值。
  await rescue.click(full)
  const warning = await text(rescue, dialog)
  assert.match(warning, /完整|整份|整文件|whole.file/i)
  assert.match(warning, /原件|原文件|原始|original/i)
  assert.ok(!warning.includes('private-current-marker') && !warning.includes('private-backup-marker'))
  // 返回不应创建待办或碰活动文件和备份，确认后也只能等待重启。
  await rescue.click(`${dialog} #metadata-confirm-back`)
  assert.equal((await status()).pending, false)
  await untouched()
  await rescue.click(full)
  await queueAndRestart(rescue, status, untouched)
  const ordinary = await pageAt(2)
  await recovery(ordinary, maintenance)
  // 用原生主题及磁盘原文确认整文件还原，而非只恢复首页字段。
  assert.equal((await status()).planProgress.phase, 'settled')
  assert.equal(nativeCommand(['ui-preferences']).theme, 'light')
  await assertTextFile(global, original)
  await retained(global, damagedGlobal, globalInode)
  // 单游戏还原来自另外的公开投影，不借用全局整文件分支。
  const row = 'tr[data-kind="config-game"][data-source="backup"][data-key="sample"]'
  const impact = await text(ordinary, `${row} [data-public-only-impact]`)
  assert.match(impact, /private|credential/i)
  await ordinary.click(`${row} label:has(input[value="restore"])`)
  await ordinary.click('#metadata-plan')
  assert.match(await text(ordinary, `${dialog} #metadata-public-only-plan-help`), /private|credential/i)
  await ordinary.click(`${dialog} #metadata-confirm-back`)
  assert.equal((await status()).pending, false)
  await assertTextFile(game, damagedGame)
  await ordinary.click('#metadata-plan')
  await queueAndRestart(ordinary, status, () => assertTextFile(game, damagedGame))
  const reopened = await pageAt(3)
  await recovery(reopened, maintenance)
  // 重开的回执区分业务字段已经核验和私密设置尚未核验。
  const result = await text(reopened, '#metadata-plan-progress[data-phase="settled"] [data-kind="config-game"][data-key="sample"]')
  assert.match(result, /public/i)
  assert.match(result, /private/i)
  const receipt = (await status()).planProgress
  assert.equal(receipt.items[0].privateFieldsUnverified, true)
  assert.equal(receipt.items[0].verified, true)
  // 公开字段还原发布新版文件，旧备份和保全原件均须保持原字节。
  const restored = configFields(await readFile(game, 'utf8'))
  assert.deepEqual(restored, { game_id: 'sample', quality: 'high' })
  await assertTextFile(gameBackup, savedGame)
  await assertTextFile(backup, original)
  await retained(game, damagedGame, gameInode)
  await quit(reopened)
  console.log('通过：损坏配置在真实窗口取消后保持原状；独立重启分别核对全局整份还原与单游戏公开字段还原、私密设置未确认的回执及原件。')
}
