import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFile, stat, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { translate } from '../../../locales/translate.mjs'
import { until } from './desktop-probe-cdp.mjs'

const kind = 'config-home-games', key = 'global', field = 'home_game_selected'
const row = `tr[data-kind="${kind}"][data-key="${key}"][data-source="trusted"]`
// 原生回执展示投影中的字段路径，配置文件本身仍使用未限定的键。
const difference = `fields.${field}`
const settingsLink = '.titlebar__actions a[href$="/settings"]'
const marker = 'drdrs_user_marker=keep this external edit'
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')

// 不持有恢复库写锁，让桌面会话自行发布报告和关闭回执。
function indexRead(directory, sql, ...params) {
  const db = new DatabaseSync(join(directory, 'index.sqlite3'), { readOnly: true, timeout: 2_000 })
  try { return db.prepare(sql).get(...params) } finally { db.close() }
}

function readHead(directory) {
  const stored = indexRead(directory, 'SELECT current,previous,generation,result FROM heads WHERE kind=? AND key=?', kind, key)
  assert.ok(stored, '原生业务保存应立即产生可信头')
  const { result, ...head } = stored
  return { head, result }
}

function configRow(report) {
  return report.items.find(item => item.kind === kind && item.key === key && item.source === 'trusted')
}

function noPlan(report) {
  return { pending: report.pending, progress: report.planProgress }
}

// 仅比较字节无法发现同名替换；保留实际文件的设备号和 inode。
async function fileState(file) {
  const { dev, ino } = await stat(file, { bigint: true })
  return { dev, ino, bytes: await readFile(file) }
}

// 索引摘要必须对应实际对象，不把同一条数据库记录重复读到当成对象仍可用。
async function objectFields(directory, digest) {
  assert.match(digest, /^[0-9a-f]{64}$/)
  const bytes = await readFile(join(directory, 'objects', digest))
  assert.equal(sha256(bytes), digest, '可信对象内容必须与头摘要相符')
  return JSON.parse(bytes).fields
}

async function startup(page, directory, status) {
  await until(() => page.run(`document.querySelector(${JSON.stringify(settingsLink)})?.checkVisibility()`), '可见的桌面设置入口')
  const { sessionId } = await status()
  // 等待本轮真实 Chromium 启动回读，不用导航或手工检查消掉可能出现的启动通知。
  await until(() => indexRead(directory, `SELECT 1 FROM state WHERE name GLOB 'browser-observation-*'
    AND json_extract(value, '$.session') = ? AND json_extract(value, '$.closed') = 0`, sessionId), '本轮 Chromium 启动观测')
  return page.run(`(() => {
    const { recovery, databaseReady, resourceMissing, startupIssue } = window.ssmt4Desktop
    const notice = document.querySelector('#data-recovery-startup')
    return { recovery, databaseReady, resourceMissing, startupIssue, alarm: notice?.innerText.trim() ?? null }
  })()`)
}

const healthyWindow = { recovery: false, databaseReady: true, resourceMissing: false, startupIssue: false, alarm: null }
const noPlanExpected = { pending: false, progress: null }

function health(report, window) {
  return { window, mode: report.mode, interrupted: report.interrupted, ...noPlan(report) }
}

// 正常状态通过页面文案确认，不能只依赖宿主回执。
async function visibleNormal(page) {
  const view = await until(() => page.run(`(() => {
    const labels = Array.from(document.querySelectorAll('.overview-stats .overview-value span:last-child'), node => node.innerText.trim())
    if (!labels.length) return
    return { mode: labels[0], session: labels[1], language: document.documentElement.lang,
      plan: !!document.querySelector('#metadata-plan-progress, #metadata-confirmation[open]') }
  })()`), '可见的正常模式和上次会话状态')
  assert.equal(view.mode, translate(view.language, 'dataRecovery.mode.normal'))
  assert.equal(view.session, translate(view.language, 'dataRecovery.notInterrupted'))
  assert.equal(view.plan, false)
}

// 不操作单选框：默认保持不变、两个方向可选、提交计划不可用。
async function visibleConflict(page) {
  const view = await until(() => page.run(`(() => {
    const row = document.querySelector(${JSON.stringify(row)})
    if (!row?.checkVisibility()) return
    return { state: row.querySelector('.state-badge').innerText.trim(), fields: row.querySelector('.detail-code')?.innerText.trim(),
      selected: Array.from(row.querySelectorAll('input:checked'), input => input.value),
      directions: Array.from(row.querySelectorAll('input:enabled'), input => input.value).sort(),
      planDisabled: document.querySelector('#metadata-plan')?.disabled,
      dialogOpen: !!document.querySelector('#metadata-confirmation[open]'), language: document.documentElement.lang }
  })()`), '异常处理中的首页游戏选择差异')
  const { language, ...details } = view
  assert.deepEqual(details, { state: translate(language, 'dataRecovery.state.changed'), fields: difference,
    selected: ['skip'], directions: ['accept', 'restore', 'skip'], planDisabled: true, dialogOpen: false })
}

// AC-001 用真实业务写者建立两个可信世代；AC-004 只改原件，不确认任一处理方向。
export async function proveConfigObservation(first, { home, global, nativeCommand, start, pageAt, maintenance, quit, status }) {
  const directory = join(home, '.SSMT4-Linux', 'Metadata')
  // 页面启动回读可能刷新原生报告；留一份此前的快照供误报警定位。
  const bootstrap = await status()
  const firstWindow = await startup(first, directory, status)
  const firstReport = await status()
  const expected = { window: healthyWindow, mode: 'normal', interrupted: false, ...noPlanExpected }
  const initial = health(firstReport, firstWindow)
  // 即使首启误报，也继续检验干净重开和未处理差异；最终不得把首启标绿。
  if (initial.window.startupIssue || initial.window.alarm || initial.mode !== 'normal') {
    const issues = bootstrap.items.filter(item => !['consistent', 'excluded', 'runtime-pending'].includes(item.state))
    console.error('空 HOME 首启提示异常；后续证据以本轮退出后已建立的基线为条件：', { initial, issues })
  }

  // 两个实际游戏 ID 让可信代次只有随业务保存才推进。
  const games = (...args) => nativeCommand(['ui-preferences', 'home-games', ...args])
  const [earlier, later] = nativeCommand(['resource-update', 'games']).slice(0, 2).map(game => game.id)
  assert.ok(earlier && later && earlier !== later, '需要两个资源清单中实际登记的游戏')
  assert.deepEqual(games('select', earlier), { ids: [earlier], selected: earlier })
  const old = readHead(directory).head
  const ids = [earlier, later]
  assert.deepEqual(games('select', later), { ids, selected: later })
  const baseline = readHead(directory).head
  assert.equal(baseline.previous, old.current)
  assert.notEqual(baseline.current, baseline.previous)
  assert.equal(baseline.generation, old.generation + 1)
  const saved = await fileState(global)
  // 报告可更新 result，但不能切换保护版本或顺手持久化当前配置。
  const verifyStorage = async (original, result) => {
    assert.deepEqual(await fileState(global), original, '观察不能替换或写回活动配置')
    assert.deepEqual(readHead(directory), { head: baseline, result })
    assert.deepEqual(await objectFields(directory, baseline.previous), { home_game_ids: earlier, [field]: earlier })
    assert.deepEqual(await objectFields(directory, baseline.current), { home_game_ids: ids.join(' '), [field]: later })
  }

  await quit(first)
  const firstClosed = await status()
  assert.deepEqual(noPlan(firstClosed), noPlanExpected)
  await verifyStorage(saved, 'consistent')
  start()
  // 干净重开必须产生新的会话身份，却保留关闭前的可信头。
  const second = await pageAt(1)
  const secondWindow = await startup(second, directory, status)
  await maintenance(second)
  await visibleNormal(second)
  const secondReport = await status()
  assert.notEqual(secondReport.sessionId, firstReport.sessionId)
  assert.deepEqual(health(secondReport, secondWindow), expected)
  assert.equal(configRow(secondReport)?.state, 'consistent')
  assert.equal(configRow(secondReport)?.generation, baseline.generation)
  await verifyStorage(saved, 'consistent')
  await quit(second)
  const secondClosed = await status()
  assert.equal(secondClosed.sessionId, secondReport.sessionId)
  assert.equal(secondClosed.clean, true, '干净退出后必须保留本轮正常关闭回执')
  assert.deepEqual(noPlan(secondClosed), noPlanExpected)
  await verifyStorage(saved, 'consistent')
  console.log('真实窗口重开并退出：未报警、未推进可信世代、未生成恢复计划。')

  // 在宿主退场后原位编辑一个受保护字段；另一款真实游戏已在原列表中，无需改列表。
  // 附加未受保护的标记，区分逐字段观察与误用可信副本覆盖全文。
  const text = saved.bytes.toString('utf8'), selected = new RegExp(`^${field}=${later}$`, 'm')
  assert.match(text, selected)
  const edited = { ...saved, bytes: Buffer.from(`${text.replace(selected, `${field}=${earlier}`)}${marker}\n`) }
  await writeFile(global, edited.bytes).catch(cause => {
    throw new Error('无法用原位编辑建立首页配置差异', { cause })
  })
  assert.deepEqual(games(), { ids, selected: earlier }, '外部内容必须仍为有效业务配置')

  // changed 是未处理的差异，pending 则只代表用户已经保存的计划，两者分别验证。
  const verifyConflict = async () => {
    const report = await status(), changed = configRow(report)
    assert.equal(report.mode, 'recovery')
    assert.deepEqual(noPlan(report), noPlanExpected, '尚未处理的差异不等于已保存恢复计划')
    assert.deepEqual({ state: changed?.state, fields: changed?.fields, generation: changed?.generation,
      actions: changed?.actions.toSorted() }, { state: 'changed', fields: [difference], generation: baseline.generation, actions: ['accept', 'restore'] })
    await verifyStorage(edited, 'changed')
  }
  // 观察两次真实启动及退出，不能用首次打开窗口时的缓存代替重开后的回读。
  for (const round of [2, 3]) {
    start()
    const page = await pageAt(round)
    await maintenance(page)
    await visibleConflict(page)
    await verifyConflict()
    await quit(page)
    await verifyConflict()
  }
  console.log('AC-004 通过：未选择处理方向，重开后差异仍可见，原文和可信世代不变，未生成恢复计划。')
  assert.deepEqual(initial, expected, 'AC-001：空 HOME 首次启动不应误报异常')
  assert.equal(firstClosed.clean, true, 'AC-001：首轮关闭必须留下干净回执')
  console.log('AC-001 通过：首次启动和干净重开都未报警，可信世代只随实际保存推进。')
}
