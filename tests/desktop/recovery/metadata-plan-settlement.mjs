import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { capture, until } from '../common/desktop-probe-cdp.mjs'

const kind = 'game_launch_profiles'
const panel = '#metadata-plan-progress'
const copy = {
  'zh-CN': {
    queued: '已排队', publishing: '已开始应用', settling: '等待最终核对', settled: '恢复已完成',
    verified: '上次核对通过', unverified: '尚未确认',
  },
  en: {
    queued: 'Queued', publishing: 'Started applying', settling: 'Awaiting final check', settled: 'Recovery completed',
    verified: 'Passed last check', unverified: 'Not yet confirmed',
  },
}

function usingDb(path, readOnly, use) {
  const connection = new DatabaseSync(path, { readOnly, timeout: 2_000 })
  try { return use(connection) } finally { connection.close() }
}

const byKey = (left, right) => left.key.localeCompare(right.key)
const selection = (key, action) => `tr[data-kind="${kind}"][data-source="trusted"][data-key="${key}"] label:has(input[value="${action}"])`

async function queuePlan(page, actions) {
  const choices = actions.map(({ key, action }) => selection(key, action))
  // 复查尚未返回时旧行仍在 DOM，但 fieldset 禁用；等待真实可选的控件，避免丢失点击。
  await until(() => page.run(`${JSON.stringify(choices)}.every(s => document.querySelector(s)?.querySelector('input:enabled'))`), '可恢复的业务项目').catch(async cause => {
    const visible = await page.run(`({ location: location.hash, rows: [...document.querySelectorAll('tr[data-kind="${kind}"]')].map(r => [r.dataset.key,r.innerText]), notice: document.body.innerText.slice(-700) })`)
    throw new Error(`未找到 ${choices[0]}：${JSON.stringify(visible)}`, { cause })
  })
  const firstChoice = JSON.stringify(choices[0])
  if (!(await page.run(`document.querySelector(${firstChoice}).checkVisibility()`))) {
    await page.click('#metadata-toggle-groups')
  }
  for (const choice of choices) {
    await page.click(choice)
    const selected = await page.run(`document.querySelector(${JSON.stringify(choice)}).querySelector('input').checked`)
    assert.equal(selected, true, `未选中 ${choice}`)
  }
  await page.click('#metadata-plan')
  await page.click('#metadata-confirmation:modal #metadata-confirm')
}

async function restart(page) {
  await page.click('#metadata-restart')
  await page.click('#metadata-confirmation:modal #metadata-confirm')
}

// 页面、原生状态和步骤表须指向同一个阶段，不从其中一个反推另外两个。
async function assertPhase(page, status, { phase, language, steps, image }) {
  const selector = `${panel}[data-scope="items"][data-phase="${phase}"]`
  const view = await until(() => page.run(`(() => {
    const panel = document.querySelector('${selector}')
    if (!panel?.checkVisibility() || !document.querySelector('#metadata-check:enabled')) return
    return {
      language: document.documentElement.lang,
      text: panel.innerText.trim(),
      cancel: Boolean(document.querySelector('#metadata-cancel:enabled')?.checkVisibility()),
      restart: Boolean(document.querySelector('#metadata-restart:enabled')?.checkVisibility()),
      items: [...panel.querySelectorAll('[data-kind][data-key][data-verified]')].map(node => ({
        kind: node.dataset.kind, key: node.dataset.key, verified: node.dataset.verified,
        text: node.innerText, visible: node.checkVisibility(),
      })),
    }
  })()`), `窗口显示 ${phase} 阶段`)
  assert.equal(view.language, language)
  assert.ok(view.text.includes(copy[language][phase]), view.text)
  // 取消和重启受真实阶段约束，与本地化后的标题无关。
  assert.equal(view.cancel, phase === 'queued', '只能取消尚未开始的待办')
  assert.equal(view.restart, phase !== 'settled', '未结算的待办仍可重启续作')
  if (phase !== 'settled') assert.doesNotMatch(view.text, /恢复已完成|Recovery completed/)

  const expected = steps.map(({ kind, key, done }) => ({ kind, key, verified: done === 1 })).sort(byKey)
  // 用游戏键对齐各项目，不依赖页面分组渲染顺序。
  const shown = view.items.sort(byKey).map(({ text, visible, verified, ...item }, i) => {
    assert.ok(visible && text.includes(item.key), `窗口没有显示项目 ${item.key}`)
    assert.ok(text.includes(copy[language][expected[i]?.verified ? 'verified' : 'unverified']), text)
    return { ...item, verified }
  })
  assert.deepEqual(shown, expected.map(item => ({ ...item, verified: String(item.verified) })))
  const report = await status()
  assert.equal(report.pending, phase !== 'settled')
  assert.equal(report.planProgress?.scope, 'items')
  assert.equal(report.planProgress.phase, phase)
  assert.deepEqual(report.planProgress.items.toSorted(byKey), expected)
  const { settledAt } = report.planProgress
  // 最终时间必须来自结算，发布或逐项回读不能提前赋值。
  if (phase === 'settled') assert.ok(Number.isSafeInteger(settledAt) && settledAt > 0)
  else assert.equal(settledAt ?? null, null)
  if (image) {
    await page.run(`document.querySelector('${panel}').scrollIntoView({block:'center'})`)
    await capture(page, image)
  }
  console.log(`[${language}/${phase}] ${view.text.replace(/\s+/g, ' ')}`)
  return settledAt
}

export async function provePlanSettlement(first, { home, env, db, saveGameProfiles, maintenance, quit, start, pageAt, status, images }) {
  await maintenance(first)
  assert.equal(await first.run('window.ssmt4Desktop.resourceMissing'), false, '业务夹具需要发布的游戏资源')
  const keys = saveGameProfiles().map(({ id }) => id)
  // 区分恢复缺失业务记录和采信仍在活动库中的外部编辑。
  const [restored, accepted] = keys
  await quit(first)

  // 可信头和业务记录来自不同的库，各自独立回读。
  const index = join(home, '.SSMT4-Linux/Metadata/index.sqlite3')
  const profiles = () => usingDb(db, true, connection => {
    const read = connection.prepare('SELECT profile FROM game_launch_profiles WHERE game_id=?')
    return keys.map(key => read.get(key)?.profile)
  })
  const heads = () => usingDb(index, true, connection => {
    const read = connection.prepare('SELECT current,generation FROM heads WHERE kind=? AND key=?')
    return keys.map(key => read.get(kind, key))
  })
  const rows = () => usingDb(index, true, connection =>
    connection.prepare('SELECT * FROM steps ORDER BY ordinal').all().map(row => ({ ...row })))
  const fault = sql => usingDb(index, false, connection => connection.exec(sql))
  const originalHeads = heads()
  // 外部写者只改业务值，不替产品生成确认凭证。
  const [oldRestore, oldAccept] = profiles().map(profile => JSON.parse(profile))
  const edited = JSON.stringify({ ...oldAccept, info: { ...oldAccept.info, displayName: 'Accept current fixture' } })
  usingDb(db, false, connection => {
    assert.equal(connection.prepare('DELETE FROM game_launch_profiles WHERE game_id=?').run(restored).changes, 1)
    assert.equal(connection.prepare('UPDATE game_launch_profiles SET profile=? WHERE game_id=?').run(edited, accepted).changes, 1)
  })

  start()
  const queueWindow = await pageAt(1)
  await maintenance(queueWindow)
  // 初始页面展示最近保存的报告；外部编辑的验收以用户实际发起的新校验为准。
  await queueWindow.click('#metadata-check')
  const selections = [{ key: restored, action: 'restore' }, { key: accepted, action: 'accept' }]
  await queuePlan(queueWindow, selections)
  await until(async () => (await status()).planProgress?.phase === 'queued', '原生宿主保存待办')
  const queued = rows()
  // 计划写入不等同开始发布；所有步骤必须仍未回读。
  assert.deepEqual(queued.map(({ key, action }) => ({ key, action })).sort(byKey), selections.toSorted(byKey))
  assert.ok(queued.every(step => step.kind === kind && step.done === 0))
  const target = queued.find(step => step.key === accepted).target
  assert.ok(target && target !== originalHeads[1].current)
  await assertPhase(queueWindow, status, { phase: 'queued', language: 'zh-CN', steps: queued })
  assert.deepEqual(profiles(), [undefined, edited])
  assert.deepEqual(heads(), originalHeads)

  // 只阻断第二个回读标记和最终删除，让产品自己发布业务数据及重试结算。
  fault(`CREATE TRIGGER fixture_hold_readback BEFORE UPDATE OF done ON steps WHEN NEW.ordinal=1
      BEGIN SELECT RAISE(ABORT,'fixture: hold second readback'); END;
    CREATE TRIGGER fixture_hold_settlement BEFORE DELETE ON steps WHEN OLD.ordinal=1
      BEGIN SELECT RAISE(ABORT,'fixture: hold final settlement'); END;`)
  await restart(queueWindow)
  const partialWindow = await pageAt(2)
  await maintenance(partialWindow)
  const partial = queued.map((step, i) => ({ ...step, done: i === 0 ? 1 : 0 }))
  await assertPhase(partialWindow, status, { phase: 'publishing', language: 'zh-CN', steps: partial, image: images[0] })
  const published = profiles()
  const restoredProfile = JSON.parse(published[0])
  assert.deepEqual(restoredProfile, oldRestore)
  assert.equal(published[1], edited)

  // 业务发布成功后，失败只应阻止可信头切换和移除步骤。
  const assertBlocked = steps => {
    assert.deepEqual(rows(), steps)
    assert.deepEqual(heads(), originalHeads, '结算失败必须回滚可信头的切换')
    assert.deepEqual(profiles(), published, '观察与失败不得回写已发布的业务值')
  }
  assertBlocked(partial)
  // 第一次释放只允许补齐逐项回读，并不授权最终结算。
  fault('DROP TRIGGER fixture_hold_readback')
  await restart(partialWindow)
  const waitingWindow = await pageAt(3)
  await maintenance(waitingWindow)
  const waiting = queued.map(step => ({ ...step, done: 1 }))
  // 每条步骤已回读仍只是等待结算，退出也不能签发成功。
  await assertPhase(waitingWindow, status, { phase: 'settling', language: 'zh-CN', steps: waiting })
  assertBlocked(waiting)
  await quit(waitingWindow)
  assertBlocked(waiting)
  await verifyFinalSettlement({ env, start, pageAt, maintenance, quit, status, images },
    { waiting, assertBlocked, fault, rows, heads, originalHeads, target, profiles, published })
}

async function verifyFinalSettlement({ env, start, pageAt, maintenance, quit, status, images },
  { waiting, assertBlocked, fault, rows, heads, originalHeads, target, profiles, published }) {

  // 用正式偏好命令切语言；计划选择的是业务库记录，不是会被偏好保存替换的配置文件。
  const language = value => execFileSync(env.SSMT4_HOST_BINARY, ['ui-preferences', 'language', value], { env })
  language('en')
  start()
  const relaunched = await pageAt(4)
  await maintenance(relaunched)
  // 先在英语页确认同一份未完成计划，再释放最终结算障碍。
  await assertPhase(relaunched, status, { phase: 'settling', language: 'en', steps: waiting, image: images[1] })
  assertBlocked(waiting)
  fault('DROP TRIGGER fixture_hold_settlement')
  // 障碍已移除时普通状态和手动检查也不得替用户隐式完成结算。
  const settling = { phase: 'settling', language: 'en', steps: waiting }
  await assertPhase(relaunched, status, settling)
  await relaunched.click('#metadata-check')
  await assertPhase(relaunched, status, settling)
  assertBlocked(waiting)

  // 只有用户确认的监督重启可触发结算；先前已回读的数据应完全不变。
  await restart(relaunched)
  const finishedWindow = await pageAt(5)
  await maintenance(finishedWindow)
  const settledAt = await assertPhase(finishedWindow, status, { phase: 'settled', language: 'en', steps: waiting, image: images[2] })
  assert.deepEqual(rows(), [], '成功后原子移除全部待办步骤')
  const [restoredHead, acceptedHead] = heads()
  // 恢复项回到已可信的值；只有采信项目推进可信代次。
  assert.deepEqual(restoredHead, originalHeads[0])
  assert.equal(acceptedHead.current, target)
  assert.equal(acceptedHead.generation, originalHeads[1].generation + 1)
  assert.deepEqual(profiles(), published)
  await quit(finishedWindow)

  // 中文重开必须读到同一次结算的时间，而不是重新生成回执。
  language('zh-CN')
  start()
  const receiptWindow = await pageAt(6)
  await maintenance(receiptWindow)
  assert.equal(await assertPhase(receiptWindow, status, { phase: 'settled', language: 'zh-CN', steps: waiting }), settledAt)
  await quit(receiptWindow)
  console.log('通过：恢复步骤回读、未结算续作和最终提交分别验证，观察不会推进计划。')
}
