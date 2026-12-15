import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { mkdir, readFile, stat, unlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { translate } from '../../../src/shared/translate.ts'
import { until } from '../common/desktop-probe-cdp.mjs'
import { stopProcess } from '../common/desktop-probe-display.mjs'
import { proveBrowserOffline } from './metadata-browser-offline.mjs'
import { hash, identity, visibleText } from './metadata-previous-generation.mjs'
import { databaseReader, trusted } from './metadata-recovery-fixtures.mjs'

// 拷贝文件会丢掉身份信息；同时记录 inode 和字节才能发现误替换。
const snapshotFiles = paths => Promise.all(paths.map(async path => [await identity(path), await readFile(path)]))

function installGame({ env, home, root }, http) {
  // 用现有下载夹具交付与结算真实安装；不自行生成游戏登记、收据或冻结清单。
  const program = `
import json
from pathlib import Path
import sys
from game.cases import enqueue, installed
from game.seed import FOLDER, GAME, seed
from support.host import Fixture
fx = Fixture(*map(Path, sys.argv[1:]))
tree = seed(fx)
with fx.host() as host:
    job = enqueue(host)
    host.phase(job, 'complete')
    installed(fx, job, tree)
print(json.dumps(dict(game=GAME, job=job, folder=FOLDER, files=list(tree))))
`
  return JSON.parse(execFileSync('python3', ['-B', '-c', program, env.SSMT4_TEST_UPGRADE_FROM || env.SSMT4_HOST_BINARY, home, http], {
    cwd: root, env: { ...env, PYTHONPATH: join(root, 'src-rust/tests/fixtures') }, encoding: 'utf8', timeout: 45_000,
  }))
}

async function verifyInstalled(page, { db, data, status, maintenance }, { game, job, folder, files }) {
  const key = `${game}/${job}`, kind = 'installed-game'
  const row = `.exception-panel .issue-item[data-issue-kind="${kind}"][data-key="${key}"]`
  await maintenance(page, true)
  await until(async () => trusted(await status(), kind, key)?.state === 'consistent', '真实安装的可信登记')
  const business = databaseReader(db)
  const registration = () => business('SELECT * FROM game_installations WHERE game_id=?', game)
  const before = registration()
  // 老版本的登记只有计划摘要；新版本优先使用独立的完整性摘要。
  const digest = before[0].integrity_sha256 ?? before[0].plan_sha256
  const object = join(data, 'Metadata/objects', digest)
  const parent = join(data, 'Game', job), body = join(parent, folder)
  const receipt = join(parent, '.ssmt4-game.json')
  const assets = [receipt, ...files.map(file => join(body, file))]
  const snapshots = () => snapshotFiles(assets)
  // 改写前核对对象确是该登记指向的内容，以排除错误夹具。
  const archiveFault = 'damaged archived evidence only'
  const archived = await readFile(object)
  assert.equal(hash(archived), digest)
  const kept = await snapshots()
  const readIndex = databaseReader(join(data, 'Metadata/index.sqlite3'))
  const heads = () => readIndex('SELECT current, previous, generation FROM heads WHERE kind=? AND key=?', kind, key)
  const prior = heads()
  assert.equal(prior.length, 1)
  // 只损坏恢复库对象，不触碰游戏本体或收据；测试不能误把两类修复当成一件事。
  await writeFile(object, archiveFault).catch(cause => { throw new Error(`无法损坏测试恢复副本：${object}`, { cause }) })
  await page.click('#metadata-check')
  await until(async () => trusted(await status(), kind, key)?.repairableGameEvidence === true, '已证明能修复的恢复副本')
  const action = `${row} .issue-game-evidence`
  assert.equal(await visibleText(page, action, '指定游戏的修复动作'), translate('en', 'dataRecovery.gameEvidence.action'))
  const showsVerify = await page.run(`!!document.querySelector(${JSON.stringify(`${row} .issue-game-verify`)})`)
  assert.equal(showsVerify, false, '仅缺恢复副本时不提供本体校验')
  await page.click(action)
  assert.equal(await visibleText(page, '#metadata-game-evidence-result', '副本读回后的实际结果'),
    translate('en', 'dataRecovery.gameEvidence.done', { game }))
  assert.equal(trusted(await status(), kind, key).state, 'consistent')
  const repairedObject = await readFile(object)
  assert.deepEqual(repairedObject, archived)
  // 异常消失不足以证明未越权，必须对照业务库、可信头及文件身份。
  assert.deepEqual(await snapshots(), kept)
  assert.deepEqual(registration(), before)
  assert.deepEqual(heads(), prior)
  const showsException = await page.run(`!!document.querySelector(${JSON.stringify(row)})`)
  assert.equal(showsException, false)
}

async function recoverGameFile(page, { data, enterNormal, http }, { job, folder, files }) {
  await enterNormal(page)
  const task = join(data, 'Game', job), body = join(task, folder)
  const relative = '媒体/CursorHi@1.25x.png', missing = join(body, relative)
  const bytes = await readFile(missing)
  // 同时保全用户本体存档和 Prefix 内容；两者不在补件清单。
  const extras = [join(body, 'my-save.sav'), join(task, 'Prefix/my-mod.ini')]
  // 独占创建防止覆盖夹具随真实下载交付的任何同名文件。
  for (const path of extras) await writeFile(path, 'player data', { flag: 'wx' })
  const protectedFiles = [...files.filter(file => file !== relative).map(file => join(body, file)), ...extras, join(task, '.ssmt4-game.json')]
  const snapshot = () => snapshotFiles(protectedFiles)
  const kept = await snapshot()
  await unlink(missing)
  // 下载服务日志可能已有安装请求，只比较本次预览和提交的新记录。
  const requests = () => readFile(join(http, 'requests.jsonl'), 'utf8')
  const start = (await requests()).length
  await page.click('.launch-bar__download[aria-haspopup="dialog"]')
  const dialog = 'dialog.game-editor[open]'
  await page.click(`${dialog} .managed-repair-preview`)
  await visibleText(page, `${dialog} [data-repair-phase="ready"]`, '修复预览已就绪')
  assert.ok((await visibleText(page, dialog, '缺件清单')).includes(relative), relative)
  await assert.rejects(
    () => stat(missing), { code: 'ENOENT' }, '预览不能提前发布缺件',
  )
  assert.deepEqual(await snapshot(), kept)
  await page.click(`${dialog} .managed-repair-apply`)
  await visibleText(page, `${dialog} [data-repair-phase="complete"]`, '补件发布并校验完成')
  const repaired = await readFile(missing)
  assert.deepEqual(repaired, bytes)
  assert.deepEqual(await snapshot(), kept)
  // 同一个资源可能被多次请求，但不能顺带重新下载其它文件。
  const fetches = (await requests()).slice(start).trim().split('\n').filter(Boolean).map(line => JSON.parse(line))
    .filter(event => event.event === 'request' && event.method === 'GET')
  assert.deepEqual([...new Set(fetches.map(event => event.source))], [`/asset${files.indexOf(relative)}`])
  await page.click(`${dialog} .editor-heading form button`)
}

async function queueLostRegistration(page, { db, data, status }, { game, job }) {
  const key = `${game}/${job}`
  const business = databaseReader(db)
  const records = () => business('SELECT * FROM game_installations WHERE game_id=?', game)
  const history = () => business('SELECT * FROM install_history WHERE job_id=?', job)
  const tasks = () => business('SELECT record FROM download_tasks WHERE job_id=?', job)
  const receipt = join(data, 'Game', job, '.ssmt4-game.json')
  // 业务历史、下载任务和磁盘收据必须跨重启保持原样。
  const persisted = async () => [history(), tasks(), await readFile(receipt), await identity(receipt)]
  const kept = await persisted()
  const [before] = records()
  // 仅移除业务登记，不模拟卸载或移走任何文件。
  {
    // 由游戏与任务双重定位删除，保留同游戏其他安装代次的保护边界。
    using writer = new DatabaseSync(db, { timeout: 2_000 })
    const removed = writer.prepare('DELETE FROM game_installations WHERE game_id=? AND job_id=?').run(game, job)
    assert.equal(removed.changes, 1)
  }
  await page.click('#metadata-check')
  const action = `.issue-item[data-issue-kind="installed-game"][data-key="${key}"] button[aria-pressed]`
  await until(async () => trusted(await status(), 'installed-game', key)?.state === 'missing', '缺少登记，不是已卸载')
  assert.deepEqual(trusted(await status(), 'installed-game', key).actions, ['restore'])
  assert.equal(await visibleText(page, action, '独立的恢复安装登记操作'), translate('en', 'dataRecovery.gameEvidence.restore'))
  await page.click(action)
  await page.click('.selection-bar .btn-primary')
  const dialog = '#metadata-confirmation:modal'
  assert.equal(await visibleText(page, `${dialog} li .detail-line`, '登记恢复不会重装游戏'), translate('en', 'dataRecovery.gameEvidence.restoreScope'))
  await page.click(`${dialog} #metadata-confirm`)
  // 确认只入队；实际安装登记必须由重启后的宿主重建。
  await until(async () => (await status()).planProgress?.phase === 'queued', '登记恢复已保存尚未执行')
  assert.deepEqual(records(), [])
  return async () => {
    const result = await until(async () => {
      const report = await status()
      return report.planProgress?.phase === 'settled' && trusted(report, 'installed-game', key)?.state === 'consistent' && report
    }, '重启后实际读回游戏安装登记')
    assert.ok(result.planProgress.items.some(row => row.kind === 'installed-game' && row.key === key && row.verified))
    // 核对影响实际启动的字段，不要求重建行重新使用同一个内部时间戳。
    const [after] = records()
    for (const name of ['game_id', 'job_id', 'entry', 'folder', 'version', 'channel', 'quality', 'plan_sha256', 'integrity_sha256', 'body_id']) {
      assert.deepEqual(after[name], before[name], name)
    }
    assert.deepEqual(await persisted(), kept)
  }
}

export async function proveExceptionActions(context) {
  const data = join(context.home, '.SSMT4-Linux')
  const http = join(context.home, 'install-http')
  const fixture = { ...context, data, http }
  let checkRestored
  await mkdir(http).catch(cause => { throw new Error(`无法创建安装介质夹具：${http}`, { cause }) })
  {
    const server = spawn('python3', ['-B', join(context.root, 'src-rust/tests/fixtures/http/download_server.py'), http],
      { env: context.env, stdio: ['ignore', 'ignore', 'inherit'] })
    // 介质服务只为安装阶段开放；错误退出也先清理子进程。
    await using media = { [Symbol.asyncDispose]: () => stopProcess(server) }
    await until(() => stat(join(http, 'ports')).catch(() => false), '私有回环介质服务')
    const installation = installGame(fixture, http)
    // 旧宿主先落下可信代次，升级不能借重新登记掩盖不兼容。
    const oldHost = context.env.SSMT4_TEST_UPGRADE_FROM || context.env.SSMT4_HOST_BINARY
    const fromOld = args => execFileSync(oldHost, args, { env: fixture.env, cwd: fixture.home, encoding: 'utf8', timeout: 15_000 })
    // 先让旧宿主完成启动和核对，再启动新窗口读同一份档案。
    const key = `${installation.game}/${installation.job}`
    fromOld([])
    assert.equal(trusted(JSON.parse(fromOld(['ui-metadata', 'check'])), 'installed-game', key)?.state, 'consistent')
    const readIndex = databaseReader(join(data, 'Metadata/index.sqlite3'))
    const head = () => readIndex("SELECT current, previous, generation FROM heads WHERE kind='installed-game' AND key=?", key)
    const baseline = head()
    assert.equal(baseline.length, 1)
    context.nativeCommand(['ui-preferences', 'language', 'en'])
    context.nativeCommand(['ui-preferences', 'home-games', 'select', installation.game])
    context.start()
    const first = await context.pageAt(0)
    // 从新宿主读回并核对可信头，不能用旧报告冒充升级成功。
    await until(async () => trusted(await context.status(), 'installed-game', key)?.state === 'consistent', '升级后原登记无异常')
    assert.deepEqual(head(), baseline)
    await recoverGameFile(first, fixture, installation)
    await verifyInstalled(first, fixture, installation)
    checkRestored = await queueLostRegistration(first, fixture, installation)
    await context.quit(first)
  }
  // 救援阶段复用重启时的业务断言，读取浏览器档案前先确认登记已恢复。
  await proveBrowserOffline(fixture, checkRestored)
  console.log('通过：已安装游戏补回当前版本的指定缺件且未改动其余文件；异常中心实修恢复副本、重启恢复登记，不重放安装任务；浏览器离线核对不消费待办。')
}
