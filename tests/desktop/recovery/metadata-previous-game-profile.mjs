import assert from 'node:assert/strict'
import { readFile, readdir, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { isDeepStrictEqual } from 'node:util'
import { capture, until } from '../common/desktop-probe-cdp.mjs'
import { assertPrivateFile, assertTextFile } from '../common/desktop-probe-files.mjs'
import { hash, identity, visibleText } from './metadata-previous-generation.mjs'

const dialog = '#metadata-confirmation:modal'
const kind = 'game_launch_profiles'

async function previewPreviousProfile(page, { selected, old, latest, candidate, status, image, assertNoValues }) {
  const selectedKey = JSON.stringify(selected)
  const row = source => `tr[data-kind="${kind}"][data-key=${selectedKey}][data-source="${source}"]`
  const previous = row('previous')
  const choice = `${previous} label:has(input:enabled[value="restore"])`
  // 先经真实手工检查，让破坏后的来源接管之前显示的健康报告。
  await page.click('#metadata-check')
  assert.equal(await visibleText(page, `${row('trusted')} .state-badge`, '损坏的最新代'), 'Cannot verify')
  assert.equal(await visibleText(page, `${previous} .item-source`, '已校验的上一代'), `Validated previous generation ${old.generation}`)
  assert.equal(await visibleText(page, choice, '可选择的上一代'), `Restore from previous generation ${old.generation}`)
  const impact = await visibleText(page, `${previous} [data-previous-impact]`, '所选启动配置的还原影响')
  assert.match(impact, /only restores recoverable settings for this game’s launch profile/)
  assert.match(impact, /keeps private fields already saved, including credentials, and does not change other games or installed files/)
  assert.ok(impact.includes(`discard changes made after generation ${old.generation}`))
  // 差异可以显示字段名，但不能在预览、原生报告或 Electron 投影中泄露内容。
  const previewText = await visibleText(page, previous, '上一代的差异字段')
  assert.match(previewText, /profile[.]info/)
  assertNoValues(previewText)
  const report = await status()
  const prior = candidate(report, 'previous')
  assert.deepEqual(prior.actions, ['restore'])
  assert.equal(prior.generation, latest.generation)
  assert.deepEqual(candidate(report, 'trusted').actions, [])
  const reportText = JSON.stringify(report)
  assertNoValues(reportText)
  const projected = await page.run('window.ssmt4Desktop.metadata.status()')
  assert.ok(candidate(projected.value, 'previous'), '上一代必须通过 Electron 投影送到窗口')
  const projectedText = JSON.stringify(projected)
  assertNoValues(projectedText)
  // 默认不选择还原，也不能采信已损坏的最新代。
  const implicit = JSON.stringify(`${previous} input:is([value="restore"]:checked, [value="accept"])`)
  assert.equal(await page.run(`Boolean(document.querySelector('#metadata-plan:disabled') &&
    !document.querySelector(${implicit}))`), true)
  if (image) {
    const panel = JSON.stringify(previous)
    await page.run(`document.querySelector(${panel}).scrollIntoView({ block: "center" })`)
  }
  await capture(page, image)
  return { choice, impact }
}

// 两个真实游戏分别记为受影响项与无关项，避免只检查单条记录。
export async function provePreviousGameProfile(first, { home, db, nativeCommand, saveGameProfiles, maintenance, quit, start, pageAt, status, images }) {
  await maintenance(first)
  assert.equal(await first.run('window.ssmt4Desktop.resourceMissing'), false, '启动配置夹具需要已发布的游戏资源')
  const [selected, other] = saveGameProfiles().map(({ id }) => id)
  await quit(first)

  const metadata = join(home, '.SSMT4-Linux', 'Metadata')
  const index = join(metadata, 'index.sqlite3')
  const readProfile = key => nativeCommand(['ui-game-profile', 'read', key])
  // 只读连接观察业务库和恢复索引，不写入步进结果。
  const query = (path, sql, ...params) => {
    const connection = new DatabaseSync(path, { readOnly: true, timeout: 2_000 })
    try { return connection.prepare(sql).all(...params) } finally { connection.close() }
  }
  const head = key => query(index, 'SELECT current,previous,generation FROM heads WHERE kind=? AND key=?', kind, key)[0]
  const profiles = (path = db) => query(path, 'SELECT game_id,profile FROM game_launch_profiles ORDER BY game_id')
  const steps = () => query(index, 'SELECT kind,key,action,target,done FROM steps ORDER BY ordinal')
  const originals = async () => (await readdir(dirname(db))).filter(name => name.startsWith('.ssmt4-recovery-db-'))
  const old = head(selected), otherHead = head(other)
  assert.ok(old && otherHead, '两个游戏均须通过实际保存创建可信头')

  nativeCommand(['ui-preferences', 'language', 'en'])
  const earlier = readProfile(selected)
  const named = (profile, displayName) => ({ ...profile, info: { ...profile.info, displayName } })
  const newer = named(earlier, 'Probe latest launch profile')
  // 用编辑器的普通改名建立下一代，未编辑的缺省分组不能写入原始档案。
  const defaults = { info: { displayName: '' }, launch: {}, runtime: {} }
  const edit = info => nativeCommand(['ui-game-profile', 'edit', selected], {
    expected: earlier, draft: { ...defaults, info }, defaults, replace: [],
  })
  assert.deepEqual(edit(newer.info), { profile: newer, conflict: false })
  const latest = head(selected)
  assert.ok(latest.previous === old.current && latest.current !== old.current && latest.generation === old.generation + 1,
    '第二次原生保存必须建立独立代次')
  // 同一旧基线再次改名必须拒绝，不能挤掉即将用于还原的上一代。
  assert.deepEqual(edit({ displayName: 'Conflicting name' }), { profile: newer, conflict: true })
  assert.deepEqual(head(selected), latest)
  const oldObject = join(metadata, 'objects', old.current), latestObject = join(metadata, 'objects', latest.current)
  assert.ok(hash(await readFile(oldObject)) === old.current && hash(await readFile(latestObject)) === latest.current,
    '两次保存的代次都须在损坏夹具前通过摘要校验')

  // 先证明健康最新代不会暴露上一代的还原入口。
  start()
  const page = await pageAt(1)
  await maintenance(page)
  await until(() => page.run('document.documentElement.lang === "en"'), '英语静态页面')
  const candidate = (report, source) => report.items.find(item => item.kind === kind && item.key === selected && item.source === source)
  await until(async () => candidate(await status(), 'trusted')?.state === 'consistent', '损坏前的最新代')
  assert.equal(candidate(await status(), 'previous'), undefined, '最新代健康时不提供上一代还原')

  // 外部编辑同时改变公开字段与凭据。SSMT4_ 由宿主保留，使用游戏可设置的变量才是可恢复现场。
  const privateEnv = [{ key: 'PROBE_TOKEN', value: 'desktop-fixture-only-private-env' }]
  const live = { ...named(earlier, 'Probe external launch edit'), launch: { env: privateEnv } }
  const otherLive = named(readProfile(other), 'Probe external unrelated edit')
  const connection = new DatabaseSync(db, { timeout: 2_000 })
  try {
    const update = connection.prepare('UPDATE game_launch_profiles SET profile=? WHERE game_id=?')
    assert.equal(update.run(JSON.stringify(live), selected).changes, 1)
    assert.equal(update.run(JSON.stringify(otherLive), other).changes, 1)
  } finally {
    connection.close()
  }
  const preimage = profiles()
  const active = await identity(db)
  const damaged = 'damaged latest profile object'
  const latestIdentity = await identity(latestObject)
  await writeFile(latestObject, damaged).catch(cause => {
    throw new Error('无法原位损坏单游戏最新可信启动配置', { cause })
  })
  assert.deepEqual(await identity(latestObject), latestIdentity, '原位损坏，不换掉登记的文件')

  // 私密夹具值包括摘要、展示名和凭据，不能被投影到窗口。
  const hidden = [old.current, latest.current, earlier.info.displayName, newer.info.displayName, live.info.displayName,
    otherLive.info.displayName, privateEnv[0].key, privateEnv[0].value]
  const assertNoValues = text => assert.ok(!hidden.some(value => text.includes(value)), '窗口和恢复报告只能展示字段名，不能展示载荷')
  const { choice, impact } = await previewPreviousProfile(page, { selected, old, latest, candidate, status, image: images[0], assertNoValues })

  // 返回、排队和取消后都检查整个发布前现场。
  const assertUnchanged = async () => {
    assert.ok(isDeepStrictEqual(profiles(), preimage), '发布前两个游戏的活动配置必须保持原样')
    assert.ok(isDeepStrictEqual(head(selected), latest), '发布前可信头不能切换')
    assert.deepEqual(await identity(db), active)
    assert.deepEqual(await originals(), [])
  }
  await confirmPreviousProfile(page, { choice, impact, selected, old, status, steps, assertNoValues, assertUnchanged, image: images[1] })

  // 只有新的监督窗口能签回读成功；排队说明不能代替最终回执。
  const restarted = await pageAt(2)
  await maintenance(restarted)
  const progress = '#metadata-plan-progress[data-phase="settled"][data-scope="items"]'
  const verified = `${progress} [data-kind="${kind}"][data-key=${JSON.stringify(selected)}][data-verified="true"]`
  assert.match(await visibleText(restarted, verified, '所选游戏启动配置结算回执'), /Passed last check/)
  const settled = await status()
  assert.equal(settled.pending, false)
  assert.deepEqual(settled.planProgress.items, [{ kind, key: selected, verified: true }])
  assert.equal(candidate(settled, 'trusted').state, 'consistent')
  assert.deepEqual(steps(), [])
  if (images[2]) await restarted.run(`document.querySelector('${progress}').scrollIntoView({ block: "center" })`)
  // 截图保留结算窗口的真实回执，不代替稍后的业务与磁盘回读。
  await capture(restarted, images[2])
  await verifyProfilePublication({ db, active, selected, other, readProfile, profiles, head, latest, old, otherHead, originals },
    { earlier, privateEnv, preimage, latestObject, damaged })
  await quit(restarted)
  console.log('通过：真实窗口取消后重新选择上一代，只还原所选游戏，现场凭据、未选记录和原库快照均保留。')
}

async function verifyProfilePublication({ db, active, selected, other, readProfile, profiles, head, latest, old, otherHead, originals },
  { earlier, privateEnv, preimage, latestObject, damaged }) {

  // 所选项只恢复公开字段，无关记录与健康数据库必须保留。
  assert.deepEqual(await identity(db), active, '原位合并不能换掉健康库')
  assert.ok(isDeepStrictEqual(readProfile(selected), { ...earlier, launch: { env: privateEnv } }), '所选项只恢复公开字段并保留现场凭据')
  assert.ok(isDeepStrictEqual(profiles().find(item => item.game_id === other), preimage.find(item => item.game_id === other)),
    '未选游戏的活动行必须逐字保留')
  assert.ok(isDeepStrictEqual(head(other), otherHead), '未选游戏的可信头不能前进')
  // 被选中的可信头只保留健康目标摘要，不再引用损坏版本。
  assert.ok(isDeepStrictEqual({ ...head(selected) }, { current: old.current, previous: null, generation: latest.generation + 1 }),
    '新可信头必须指向所选的上一代且移除损坏代次引用')
  // 损坏的对象仍保留以供诊断；恢复使用的是另一代的对象。
  await assertTextFile(latestObject, damaged)
  const kept = await originals()
  assert.equal(kept.length, 1)
  // 保全库是两行原始业务值的可读快照，不能是当前库的别名。
  const sealed = join(dirname(db), kept[0], 'original', 'ssmt4.sqlite3')
  // 保全库包含现场的私密凭据；权限须限制为当前用户读写。
  await assertPrivateFile(sealed)
  assert.notDeepEqual(await identity(sealed), active)
  // 保全副本与活动库是不同的文件；读回仍须包含两个原始记录。
  assert.ok(isDeepStrictEqual(profiles(sealed), preimage), '保全库必须包含发布前的两个原始记录和夹具凭据')
}

// 返回确认框、取消已保存待办和正式监督重启必须各走一次。
async function confirmPreviousProfile(page, { choice, impact, selected, old, status, steps, assertNoValues, assertUnchanged, image }) {
  const submit = async () => {
    await page.click('#metadata-plan')
    await page.click(`${dialog} #metadata-confirm`)
    await until(async () => (await status()).planProgress?.phase === 'queued', '上一代待办已保存')
    const [step, extra] = steps()
    assert.ok(step && !extra && step.kind === kind && step.key === selected
      && step.action === 'restore' && step.target === old.current && step.done === 0, '只能排队选中的上一代')
    await assertUnchanged()
  }
  await page.click(choice)
  await page.click('#metadata-plan')
  const confirmText = await visibleText(page, `${dialog} li[data-source="previous"]`, '确认所选游戏、代次及差异字段')
  assert.ok(confirmText.includes(`Game launch profile: ${selected}`) && confirmText.includes(impact) && confirmText.includes('profile.info'))
  assert.equal(await page.run(`document.querySelectorAll('${dialog} .confirm-item').length`), 1)
  assertNoValues(confirmText)
  await capture(page, image)
  await page.click(`${dialog} #metadata-confirm-back`)
  await until(() => page.run(`!document.querySelector('${dialog}')`), '返回而不保存待办')
  assert.equal((await status()).pending, false)
  assert.deepEqual(steps(), [])
  await assertUnchanged()

  await submit()
  await page.click('#metadata-cancel')
  await until(async () => !(await status()).pending, '已取消第一份待办')
  assert.deepEqual(steps(), [])
  await assertUnchanged()
  await page.click(choice)
  await submit()
  await page.click('#metadata-restart')
  await page.click(`${dialog} #metadata-confirm`)
}
