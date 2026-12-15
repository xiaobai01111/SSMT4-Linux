import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { cp, lstat, mkdir, readFile, rename, stat, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { capture, until } from '../common/desktop-probe-cdp.mjs'
import { browserProfilePath } from './metadata-browser-archive.mjs'
import { assertFileBytes } from '../common/desktop-probe-files.mjs'

const blocker = 'dataRecovery.reason.browserProfileCompensation'
const panel = '#metadata-plan-progress[data-scope="browser"][data-phase="publishing"]'
const copy = {
  'zh-CN': ['复制到其他存储', '请勿移动、覆盖或删除', '重启不会继续重建'],
  en: ['to separate storage', 'Do not move, overwrite, or delete', 'Restarting will not resume the rebuild'],
}

// 保护态必须同时禁止取消和再次发布，并说明用户可以如何保全两份目录。
async function protectedWindow(page, { maintenance, status }, language, image) {
  await maintenance(page)
  const selector = JSON.stringify(panel)
  const view = await until(() => page.run(`(() => {
    const section = document.querySelector(${selector})
    const cancel = document.querySelector('#metadata-cancel')
    const rebuild = document.querySelector('#metadata-profile-rebuild')
    if (!section?.checkVisibility() || !cancel?.checkVisibility() || !rebuild || !document.querySelector('#metadata-check:enabled')) return
    return { text: section.innerText, language: document.documentElement.lang,
      recovery: window.ssmt4Desktop.recovery, cancel: cancel.disabled, rebuild: rebuild.disabled,
      receipt: Boolean(document.querySelector('#metadata-profile-receipt, #metadata-rebuild-receipt')) }
  })()`), '档案补偿保护提示及禁用的恢复控件')
  const { text, ...state } = view
  assert.deepEqual(state, { language, recovery: true, cancel: true, rebuild: true, receipt: false })
  for (const hint of ['.browser-profile-original-*', '.browser-profile-*', ...copy[language]]) assert.ok(text.includes(hint), text)
  // 真实窗口的按钮状态不能代替原生待办，后者必须仍处于发布中。
  const report = await status()
  assert.equal(report.pending, true)
  assert.deepEqual(report.planProgress, { scope: 'browser', phase: 'publishing', items: [], blocker })
  // 保存中的界面不是成功，浏览器重建时间必须仍然缺席。
  assert.equal(report.browserProfileRebuiltAt ?? null, null)
  if (image) await page.run(`document.querySelector(${selector}).scrollIntoView({block:'start'})`)
  await capture(page, image)
  console.log(`[${language}] ${text.replace(/\s+/g, ' ').trim()}`)
}

async function presetProtection(data, active, clean) {
  const root = dirname(active), id = randomUUID()
  const archive = join(root, `.browser-profile-original-${id}`), stage = join(root, `.browser-profile-${id}`)
  // 与原生重开夹具相同：只在宿主已退出时布置保全目录、暂存及已提交的保护记录。
  const token = Buffer.from(id.replaceAll('-', ''), 'hex')
  let ino
  try {
    await rename(active, archive)
    await cp(clean, stage, { recursive: true })
    await writeFile(join(stage, '.ssmt4-profile-rebuild'), token, { mode: 0o600 })
    ino = (await stat(stage, { bigint: true })).ino
  } catch (cause) {
    throw new Error('无法保留 Chromium 原档案并准备发布暂存', { cause })
  }
  const db = new DatabaseSync(join(data, 'Metadata/index.sqlite3'))
  // 保护记录与暂存卷身份一次提交，产品重开时应识别同一组文件。
  try {
    const { name } = db.prepare("SELECT name FROM state WHERE name GLOB 'browser-profile-volume:*'").get()
    const volume = name.slice('browser-profile-volume:'.length, name.lastIndexOf(':'))
    const insert = db.prepare('INSERT INTO state VALUES(?,?)')
    db.exec('BEGIN IMMEDIATE')
    insert.run('browserProfileStage', JSON.stringify({ id, identity: `${volume}:${ino}` }))
    insert.run('publishing', 'true')
    insert.run('browserProfileCompensation', JSON.stringify(name))
    db.exec('COMMIT')
  } finally { db.close() }
  return { archive, stage, token, ino }
}

export async function proveBrowserCompensation(context) {
  const { home, env, start, pageAt, status, maintenance, quit, nativeCommand, image } = context
  const data = join(home, '.SSMT4-Linux'), active = browserProfilePath(env), clean = join(home, 'clean-electron')
  const original = 'Local State'
  let originalBytes, originalInode
  try {
    await rename(active, clean)
    await mkdir(active, { mode: 0o700 })
    originalBytes = await readFile(join(clean, original))
    // Chromium 形状来自已关闭的真实档案；空的存储目录不带本轮书签。
    await writeFile(join(active, original), originalBytes)
    await mkdir(join(active, 'Local Storage'), { mode: 0o700 })
    originalInode = (await stat(active, { bigint: true })).ino
  } catch (cause) {
    throw new Error('无法从已关闭的测试档案布置无书签原件', { cause })
  }

  // 由真实页面确认待办，夹具仅构造补偿保护状态。
  start()
  const preview = await pageAt(1)
  await maintenance(preview)
  await preview.click('#metadata-profile-preview input[type=checkbox]:enabled')
  await preview.click('#metadata-profile-rebuild')
  await preview.click('#metadata-confirmation:modal #metadata-confirm')
  await until(async () => (await status()).pending, '已确认但未发布的 Chromium 待办')
  await quit(preview)

  // 两份保全目录在中英文窗口和监督重启期间都要保持可辨。
  const { archive, stage, token, ino } = await presetProtection(data, active, clean)
  nativeCommand(['ui-preferences', 'language', 'zh-CN'])
  start()
  const first = await pageAt(2)
  await protectedWindow(first, context, 'zh-CN', image)
  // 语言切换通过监督重启生效；保护态不能因重启重新发布。
  nativeCommand(['ui-preferences', 'language', 'en'])
  await first.click('#metadata-restart')
  await first.click('#metadata-confirmation:modal #metadata-confirm')
  const reopened = await pageAt(3)
  await protectedWindow(reopened, context, 'en')
  await quit(reopened)

  // 原生入口拒绝必须独立成立，不能靠页面禁用控件实现阻止。
  for (const action of ['apply', 'cancel']) {
    assert.throws(() => nativeCommand(['ui-metadata', action]), /无法确认 Chromium 原档案已安全退回/)
  }
  await assert.rejects(lstat(active), { code: 'ENOENT' })
  // 活动位置仍缺失，表明产品未用空档案掩盖补偿失败。
  const archivedOriginal = await stat(archive, { bigint: true })
  assert.equal(archivedOriginal.ino, originalInode)
  await assertFileBytes(join(archive, original), originalBytes)
  // 暂存凭据和系统内容仍属同一份目录，不能由空目录占位。
  const retainedStage = await stat(stage, { bigint: true })
  assert.equal(retainedStage.ino, ino)
  await assertFileBytes(join(stage, original), originalBytes)
  await assertFileBytes(join(stage, '.ssmt4-profile-rebuild'), token)
  console.log('通过：中英文真实窗口显示双份保全与人工恢复指引；重启不发布、不签成功，禁止取消，两处目录及原内容保留。')
}
