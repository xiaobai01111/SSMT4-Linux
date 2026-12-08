import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFile, readdir, rename, stat, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { capture, until } from './desktop-probe-cdp.mjs'
import { assertTextFile } from './desktop-probe-files.mjs'

const kind = 'config-home-games', key = 'global'
const row = source => `tr[data-kind="${kind}"][data-key="${key}"][data-source="${source}"]`
const action = (source, value) => `${row(source)} label:has(input[value="${value}"])`
const dialog = '#metadata-confirmation:modal'
const secret = 'desktop-private-previous-fixture'
// 内容地址和原文件身份分别验证；保全允许移动原件，不允许同名换件。
export const hash = bytes => createHash('sha256').update(bytes).digest('hex')

export async function identity(path) {
  const { dev, ino } = await stat(path, { bigint: true })
  return { dev, ino }
}

export function visibleText(page, selector, description) {
  return until(() => page.run(`(() => {
    const node = document.querySelector(${JSON.stringify(selector)})
    return node?.checkVisibility() && node.innerText.trim()
  })()`), description)
}

// 健康最新代、有独立 .bak、上一代可用是不同来源，不能只核对项目种类。
function recoveryRow(report, source) {
  return report.items.find(item => item.kind === kind && item.key === key && item.source === source)
}

export async function provePreviousGeneration(first, { home, env, global, start, pageAt, maintenance, quit, status, images }) {
  await maintenance(first)
  assert.equal(await first.run('window.ssmt4Desktop.resourceMissing'), false, '上一代夹具需要已发布的游戏资源')
  await quit(first)

  const metadata = join(home, '.SSMT4-Linux', 'Metadata')
  const object = digest => join(metadata, 'objects', digest)
  const query = (sql, ...params) => {
    const db = new DatabaseSync(join(metadata, 'index.sqlite3'), { readOnly: true, timeout: 2_000 })
    try { return db.prepare(sql).all(...params).map(value => ({ ...value })) } finally { db.close() }
  }
  const head = () => query('SELECT current,previous,generation FROM heads WHERE kind=? AND key=?', kind, key)[0]
  const steps = () => query('SELECT id,kind,key,action,target,done FROM steps ORDER BY ordinal')
  const originals = async () => (await readdir(dirname(global))).filter(name => name.startsWith('.ssmt4-recovery-'))
  // 可信头由原生偏好写入建立；独立只读连接拿到写入后的实际代次。
  const preferences = (...args) => JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, ['ui-preferences', ...args], {
    env, encoding: 'utf8', timeout: 15_000,
  }))

  preferences('language', 'en')
  const earlier = { ids: ['alpha'], selected: 'alpha' }
  assert.deepEqual(preferences('home-games', 'select', 'alpha'), earlier)
  const old = head()
  assert.match(old?.current, /^[0-9a-f]{64}$/)
  assert.deepEqual(preferences('home-games', 'select', 'beta'), { ids: ['alpha', 'beta'], selected: 'beta' })
  const latest = head()
  assert.equal(latest.previous, old.current)
  assert.notEqual(latest.current, old.current)
  assert.equal(latest.generation, old.generation + 1)
  const oldIdentity = await identity(object(old.current))
  const oldBytes = await readFile(object(old.current)), latestBytes = await readFile(object(latest.current))
  assert.equal(hash(oldBytes), old.current)
  assert.equal(hash(latestBytes), latest.current)
  // 在造故障前验证两个实际对象，而非只检查索引存了两个不同的键。

  // 独立的 .bak 保存最新有效字节，不使用索引里的上一代（其中还没有 beta）。
  const backup = join(dirname(global), 'global.bak'), parked = join(home, 'parked-global.bak')
  const configured = await readFile(global, 'utf8')
  assert.match(configured, /^home_game_ids=alpha beta$/m)
  assert.match(configured, /^home_game_selected=beta$/m)
  await writeFile(backup, configured, { flag: 'wx', mode: 0o600 }).catch(cause => {
    throw new Error('无法保留最新的有效首页配置备份', { cause })
  })
  const backupIdentity = await identity(backup)
  // 先让正常会话完成观测，再把活动配置改为外部版本。
  start()
  const page = await pageAt(1)
  await maintenance(page)
  await until(async () => recoveryRow(await status(), 'trusted')?.state === 'consistent', '最新代与活动首页设置一致')
  await until(() => page.run('document.documentElement.lang === "en"'), '英语静态页面')

  // 现场的列表和选中项都不同，私有字段不应出现在候选或确认说明中。
  const live = configured.replace(/^home_game_ids=alpha beta$/m, 'home_game_ids=alpha beta outside')
    .replace(/^home_game_selected=beta$/m, 'home_game_selected=outside') + `api_token=${secret}\n`
  await writeFile(global, live).catch(cause => {
    throw new Error('无法构造未采信的外部首页设置', { cause })
  })
  const liveIdentity = await identity(global)
  await page.click('#metadata-check')
  assert.equal(await visibleText(page, `${row('backup')} .item-source`, '单独的 .bak 来源'), 'Validated .bak backup')
  assert.equal(await visibleText(page, action('backup', 'restore'), '.bak 的独立还原动作'), 'Restore from validated .bak')
  const healthy = await status()
  const trusted = recoveryRow(healthy, 'trusted'), backupRow = recoveryRow(healthy, 'backup')
  assert.equal(trusted.state, 'changed')
  assert.deepEqual([...trusted.actions].sort(), ['accept', 'restore'])
  assert.deepEqual(backupRow.actions, ['restore'])
  // 健康最新代存在时，独立备份可用不意味着上一代应被列出。
  assert.equal(recoveryRow(healthy, 'previous'), undefined, '最新代健康时不提供上一代还原')

  // 两种未发布路径都须保持原 inode，不能留下保全目录或新可信头。
  const unchanged = async () => {
    await assertTextFile(global, live)
    assert.deepEqual(await identity(global), liveIdentity)
    assert.deepEqual(head(), latest)
    assert.deepEqual(await originals(), [])
  }
  const damaged = await queuePreviousHome(page, { backup, parked, object, latest, old, status, steps,
    trusted, backupRow, images, unchanged })
  await verifyHomeRestoration({ pageAt, maintenance, status, preferences, steps, head, quit, originals },
    { global, liveIdentity, live, parked, backupIdentity, configured, backup, old, latest, oldIdentity, object, damaged,
      earlier, image: images[2] })
  console.log('通过：真实窗口区分最新代、.bak 和已校验的上一代；取消不写盘，确认重启后仅还原首页字段，原件保全并完成结算。')
}

async function queuePreviousHome(page, { backup, parked, object, latest, old, status, steps, trusted, backupRow, images, unchanged }) {
  // 移开 .bak，再原位破坏最新对象；两者不能冒充经过核验的上一代。
  const damaged = 'damaged latest object'
  let latestIdentity
  try {
    await rename(backup, parked)
    latestIdentity = await identity(object(latest.current))
    await writeFile(object(latest.current), damaged)
  } catch (cause) {
    throw new Error('无法隔离独立备份并损坏最新可信对象', { cause })
  }
  // 重跑校验后才检查损坏状态，不能沿用移开备份前的报告。
  assert.deepEqual(await identity(object(latest.current)), latestIdentity, '原位损坏，不换掉登记的文件')
  await page.click('#metadata-check')
  const takePrevious = action('previous', 'restore')
  assert.equal(await visibleText(page, `${row('previous')} .item-source`, '已验证的上一代来源'), `Validated previous generation ${old.generation}`)
  assert.equal(await visibleText(page, `${row('trusted')} .item-source`, '单独的最新代来源'), `Trusted generation ${latest.generation}`)
  assert.equal(await visibleText(page, `${row('trusted')} .state-badge`, '最新代损坏的状态'), 'Cannot verify')
  assert.equal(await visibleText(page, takePrevious, '上一代专属还原动作'), `Restore from previous generation ${old.generation}`)
  const impact = await visibleText(page, `${row('previous')} [data-previous-impact]`, '上一代的还原范围和风险')
  assert.match(impact, /only restores the home game list and selection, not installed game files or other settings/)
  assert.ok(impact.includes(`generation ${latest.generation}) could not be verified`) && impact.includes(`discard changes made after generation ${old.generation}; the exact changes are unknown`), impact)
  // 独立备份消失后，上一代须有独立身份，不能复用旧候选。
  assert.equal(await page.run(`Boolean(document.querySelector('${row('backup')}'))`), false, '移走 .bak 后不能把它误认成上一代')
  const report = await status()
  const previous = recoveryRow(report, 'previous')
  assert.deepEqual(previous.actions, ['restore'])
  assert.equal(previous.generation, latest.generation)
  assert.notEqual(previous.id, trusted.id)
  assert.notEqual(previous.id, backupRow.id)
  assert.deepEqual(recoveryRow(report, 'trusted').actions, [])
  assert.equal(recoveryRow(report, 'backup'), undefined)
  const projectedReport = JSON.stringify(report)
  assert.ok(!projectedReport.includes(secret))
  await capture(page, images[0])

  // 确认框须重申还原影响，不能显示候选或现场中的私密内容。
  await page.click(takePrevious)
  await page.click('#metadata-plan')
  assert.equal(await visibleText(page, `${dialog} li[data-source="previous"] [data-previous-impact]`, '确认框再次说明上一代还原影响'), impact)
  const confirmation = await visibleText(page, dialog, '实际还原确认框')
  assert.match(confirmation, /Newer changes to those items may be lost/)
  assert.ok(!confirmation.includes(secret))
  await capture(page, images[1])
  // 返回后同时核对持久状态和步骤表，不能只观察对话框消失。
  await page.click(`${dialog} #metadata-confirm-back`)
  await until(() => page.run(`!document.querySelector('${dialog}')`), '返回而不保存计划')
  const cancelled = await status()
  assert.equal(cancelled.pending, false)
  assert.deepEqual(cancelled.planProgress, report.planProgress)
  assert.deepEqual(steps(), [])
  await unchanged()

  // 返回仍保留窗口中的选项；真正点击确认才写入待办，重启前不会发布数据。
  await page.click('#metadata-plan')
  await page.click(`${dialog} #metadata-confirm`)
  await until(async () => (await status()).planProgress?.phase === 'queued', '上一代还原计划已保存')
  assert.deepEqual(steps(), [{ id: previous.id, kind, key, action: 'restore', target: old.current, done: 0 }])
  // 完成确认只建立指向旧对象的单个步骤，原件仍尚未发布。
  await unchanged()
  await page.click('#metadata-restart')
  await page.click(`${dialog} #metadata-confirm`)

  return damaged
}

async function verifyHomeRestoration({ pageAt, maintenance, status, preferences, steps, head, quit, originals },
  { global, liveIdentity, live, parked, backupIdentity, configured, backup, old, latest, oldIdentity, object, damaged, earlier, image }) {
  // 只有新的监督窗口应能见到真实回读，不能在旧窗显示排队成功当成结算。
  const restarted = await pageAt(2)
  await maintenance(restarted)
  const progress = '#metadata-plan-progress[data-phase="settled"][data-scope="items"]'
  assert.match(await visibleText(restarted, `${progress} [role="status"]`, '重启后可见的最终结算'), /Recovery completed/)
  assert.match(await visibleText(restarted, `${progress} [data-kind="${kind}"][data-key="${key}"][data-verified="true"]`, '首页项的最终回读'), /Passed last check/)
  await capture(restarted, image)
  const settled = await status()
  assert.equal(settled.pending, false)
  // 回执、可信状态和步骤表共同证明结算完成，而非仅成功排队。
  assert.equal(settled.planProgress.phase, 'settled')
  assert.ok(Number.isSafeInteger(settled.planProgress.settledAt) && settled.planProgress.settledAt > 0)
  assert.deepEqual(settled.planProgress.items, [{ kind, key, verified: true }])
  assert.equal(recoveryRow(settled, 'trusted').state, 'consistent')
  assert.deepEqual(steps(), [])

  // 首页投影以外的凭据不是上一代恢复的一部分，保留在当前活动配置。
  assert.deepEqual(preferences('home-games'), earlier)
  const restored = await readFile(global, 'utf8')
  assert.match(restored, /^home_game_ids=alpha$/m)
  assert.match(restored, /^home_game_selected=alpha$/m)
  assert.ok(restored.includes(`api_token=${secret}\n`), '活动配置中的私有字段不能被上一代覆盖')
  const kept = await originals()
  // 保全原件和独立 .bak 各核对身份，既不能篡改也不能互换。
  assert.equal(kept.length, 1)
  const retained = join(dirname(global), kept[0], 'global.conf')
  assert.deepEqual(await identity(retained), liveIdentity)
  await assertTextFile(retained, live)
  assert.notDeepEqual(await identity(global), liveIdentity)
  assert.deepEqual(await identity(parked), backupIdentity)
  await assertTextFile(parked, configured)
  const misplacedBackup = stat(backup)
  await assert.rejects(misplacedBackup, { code: 'ENOENT' })
  assert.deepEqual(head(), { current: old.current, previous: null, generation: latest.generation + 1 })
  // 新可信头指向先前有效的对象，不能覆盖坏对象伪造校验成功。
  assert.deepEqual(await identity(object(old.current)), oldIdentity)
  const retainedObject = await readFile(object(old.current))
  assert.equal(hash(retainedObject), old.current)
  await assertTextFile(object(latest.current), damaged)
  await quit(restarted)
}

