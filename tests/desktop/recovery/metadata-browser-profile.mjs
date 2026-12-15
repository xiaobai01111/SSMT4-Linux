import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { lstat, mkdir, readFile, readdir, rename, stat, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { capture, until } from '../common/desktop-probe-cdp.mjs'
import { browserProfilePath } from './metadata-browser-archive.mjs'

// HTTP 来源只走首次原生观测。书签与 file 来源共用 ID，但名称和 URL 刻意不同。
export const historicalRecords = {
  bookmarks: { formatVersion: 1, links: [{ id: 1, name: 'Historical fixture', url: 'https://example.org/historical' }] },
}
export const browserProfileRecords = {
  bookmarks: { formatVersion: 1, links: [...historicalRecords.bookmarks.links,
    { id: 7, name: 'Second historical fixture', url: 'https://example.org/second' }] },
  'mod-preferences': {
    formatVersion: 1,
    preferences: {
      defaultFilter: 'disabled', localSort: 'name', showModDetails: false, autoEnableOnImport: false,
      confirmBatchDisable: false, defaultRemoteSource: 'github', defaultRemoteSort: 'likes',
      autoEnableRemoteInstall: true, organizeByCategory: false,
    },
  },
}

// 保存和回读都走真实子进程；不把 CDP 窗口的内存值当作落盘证据。
function runJson(binary, args, { root, env, input }) {
  return JSON.parse(execFileSync(binary, args, { cwd: root, env, input: JSON.stringify(input), encoding: 'utf8', timeout: 20_000 }))
}

function nativeMods(context, input) {
  // 原生启动器的 Mod 开关与 HTTP 偏好是不同的存储，不能用一份回执作证。
  const { root, env } = context
  return runJson(env.SSMT4_HOST_BINARY, ['ui-migoto', input ? 'save' : 'read'], { root, env, input })
}

async function identity(path) {
  // Linux 的 inode 可能超过 JavaScript 可精确表示的整数范围。
  const { dev, ino } = await stat(path, { bigint: true })
  return [dev, ino]
}

async function fileSnapshot(path) {
  const bytes = await readFile(path).catch(cause => { throw new Error(`无法读取保全夹具 ${path}`, { cause }) })
  return { id: await identity(path), bytes }
}

async function archiveProfile(context) {
  const { db, global, home, env } = context
  const data = join(home, '.SSMT4-Linux'), profile = browserProfilePath(env), original = join(home, 'original-electron')
  // 原档案保留在临时数据根之外，游戏现场和数据库内容各有独立的原生证据。
  const marker = 'profile-sentinel', game = join(data, 'Game/42'), save = join(game, 'fixture-save')
  assert.equal(nativeMods(context, { enabled: true }).enabled, true)
  try {
    // 存档没有后备对象；若维护代码碰到游戏树，必须由现场字节暴露。
    await mkdir(game, { recursive: true, mode: 0o700 })
    await writeFile(save, 'native game save')
    await writeFile(join(profile, marker), 'file outside the supported browser records')
    const before = { profile: await identity(profile), db: await identity(db), global: await fileSnapshot(global),
      save: await fileSnapshot(save), marker: await fileSnapshot(join(profile, marker)) }
    // 宿主已关闭，移走整个档案而不是清理某一项记录。
    await rename(profile, original)
    if (context.reset) await mkdir(profile, { mode: 0o700 })
    const resetIdentity = context.reset ? await identity(profile) : null
    return { profile, original, marker, before, save, resetIdentity }
  } catch (cause) {
    throw new Error('无法封存临时 Chromium 档案或记录原生数据的保全夹具', { cause })
  }
}

async function provePreview(page, context, origin) {
  const { status, images: [image] } = context
  const { mode, browserProfileRebuild: preview } = await status()
  assert.equal(mode, 'recovery')
  // 公开报告只标明来源和种类，不包含任何实际书签或偏好值。
  const order = (a, b) => a.origin.localeCompare(b.origin) || a.kind.localeCompare(b.kind)
  assert.equal(preview.blocker, null)
  assert.deepEqual(preview.items.map(({ origin, kind }) => ({ origin, kind })).sort(order), [
    { origin: 'file://', kind: 'browser-bookmarks' }, { origin, kind: 'browser-bookmarks' },
    { origin, kind: 'browser-mod-preferences' },
  ].sort(order))
  assert.equal(typeof preview.items[0].id, 'string')
  const visible = JSON.stringify(preview)
  assert.ok(!visible.includes('Historical fixture'))
  // 只认可真实渲染出来的行；报告正确但页面隐藏时不能通过。
  const rows = await until(() => page.run(`(() => {
    const rows = [...document.querySelectorAll('#metadata-profile-preview tbody tr')]
    return rows.length && rows.every(row => row.checkVisibility({opacityProperty:true, visibilityProperty:true})) &&
      rows.map(row => [row.querySelector('code')?.textContent.trim(), row.querySelector('th[scope=row]')?.textContent.trim()])
  })()`), '可见的档案重建来源预览')
  assert.deepEqual(rows.map(([source]) => source).sort(), ['file://', origin, origin])
  assert.equal(new Set(rows.filter(([source]) => source === origin).map(([, kind]) => kind)).size, 2)
  if (image) await page.run('document.querySelector("#metadata-profile-preview").scrollIntoView({block:"start"})')
  await capture(page, image)
  // 缺失档案覆盖全选；已有空档案故意不选 HTTP 的 Mod 偏好，发布后从真实 Chromium 分别回读。
  const expected = preview.items.map(({ kind }, index) => ({
    kind, number: index + 1, outcome: context.reset && kind === 'browser-mod-preferences' ? 'notSelected' : 'verified',
  }))
  return { expected, ids: preview.items.filter(item => !context.reset || item.kind === 'browser-bookmarks').map(item => item.id) }
}

async function unchanged(status, { profile, resetIdentity }, pending) {
  await until(async () => (await status()).pending === pending, pending ? '已保存的档案重建待办' : '没有档案重建待办')
  // lstat 也能抓到目标位置被提前占成悬空链接。
  if (resetIdentity) {
    assert.deepEqual(await identity(profile), resetIdentity)
    const entries = await readdir(profile)
    assert.deepEqual(entries, [])
  } else {
    await assert.rejects(lstat(profile), { code: 'ENOENT' })
  }
  const report = await status()
  assert.equal(report.browserProfileRebuiltAt ?? null, null)
  assert.equal(report.browserProfileRebuildReceipt ?? null, null)
}

async function queueThroughWindow(page, { notPublished, image, ids }) {
  async function choose() {
    for (const id of ids) await page.click(`#metadata-profile-preview input[type=checkbox][value="${id}"]:not(:checked)`)
  }
  await choose()
  // 退出对话框和取消已落盘的待办是两个不同的取消路径，都不能建立活动档案。
  await page.click('#metadata-profile-rebuild')
  await until(() => page.run('Boolean(document.querySelector("#metadata-confirmation:modal"))'), '档案重建确认框')
  await notPublished(false)
  await capture(page, image)
  await page.click('#metadata-confirmation button[autofocus]')
  await until(() => page.run('!document.querySelector("#metadata-confirmation[open]")'), '已关闭的确认框')
  await notPublished(false)

  // 每次确认先核对原生待办，再通过页面提交下一步。
  await page.click('#metadata-profile-rebuild'); await page.click('#metadata-confirm')
  await notPublished(true)
  await page.click('#metadata-cancel')
  await notPublished(false)
  await choose()
  await page.click('#metadata-profile-rebuild'); await page.click('#metadata-confirm')
  await notPublished(true)
  // 重启必须由同一监督进程完成；探针不再次派生宿主。
  await page.click('#metadata-restart'); await page.click('#metadata-confirm')
}

async function receipt(page, status, { image, expected }) {
  // 在新窗口重新进入设置，不沿用受限窗口的预览状态。
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
  const visible = await until(() => page.run(`(() => {
    const rows = [...document.querySelectorAll('#metadata-profile-receipt li[data-outcome]')];
    return rows.length > 0 && rows.every(row => row.checkVisibility()) &&
      rows.map(row => ({number:Number(row.dataset.number), kind:row.dataset.kind, outcome:row.dataset.outcome}));
  })()`), '可见的档案重建回执')
  assert.deepEqual(visible, expected)
  const text = await page.run('document.querySelector("#metadata-profile-receipt").innerText')
  assert.match(text, /已恢复并核验/)
  if (expected.some(item => item.outcome === 'notSelected')) assert.match(text, /未逐项恢复：未选/)
  assert.doesNotMatch(text, /example[.]org|127[.]0[.]0[.]1|file:\/\/|Historical fixture/)
  if (image) await page.run('document.querySelector("#metadata-profile-receipt").scrollIntoView({block:"start"})')
  await capture(page, image)
  const { browserProfileRebuiltAt: published, browserProfileRebuildReceipt, rebuiltAt, pending } = await status()
  assert.deepEqual(browserProfileRebuildReceipt, expected)
  assert.ok(Number.isSafeInteger(published) && published > 0, '回执必须包含发布的毫秒时间戳')
  assert.equal(rebuiltAt ?? null, null, '档案重建不能填充原生数据库重建回执')
  assert.equal(pending, false)
  return published
}

function proveOfflineOrigin(context, profile, origin) {
  // 普通窗口已退出；用独立真实 Chromium 维护进程从同一端口回读，不查询可信备份目录。
  const { root, env } = context
  const worker = join(root, 'electron/entry/browser-maintenance.mjs')
  const workerEnv = { ...env, NODE_OPTIONS: undefined, SSMT4_BROWSER_MAINTENANCE_PROFILE: profile }
  // 请求没有写入动作，也不需要开发站点或 DevTools 管道。
  const result = runJson(env.SSMT4_ELECTRON, [`--user-data-dir=${profile}`, worker],
    { root, env: workerEnv, input: { page: origin, change: null } })
  const records = context.reset ? { bookmarks: browserProfileRecords.bookmarks } : browserProfileRecords
  assert.deepEqual(result, { records, unreadable: [], credentials: [] })
}

async function provePreserved(context, archive) {
  const { before, profile, original, marker, save } = archive
  assert.deepEqual(await identity(original), before.profile, '原档案不能被覆盖')
  assert.notDeepEqual(await identity(profile), before.profile, '活动档案不能重用原目录')
  // 发布的是备份支持的记录，不是原档案目录的整树复制。
  assert.deepEqual(await fileSnapshot(join(original, marker)), before.marker)
  await assert.rejects(lstat(join(profile, marker)), { code: 'ENOENT' })
  assert.deepEqual(await fileSnapshot(context.global), before.global)
  assert.deepEqual(await fileSnapshot(save), before.save)
  assert.deepEqual(await identity(context.db), before.db)
  if (archive.resetIdentity) {
    const root = join(context.env.XDG_DATA_HOME, 'ssmt4-linux')
    const kept = (await readdir(root)).filter(name => name.startsWith('.browser-profile-original-'))
    assert.equal(kept.length, 1)
    assert.deepEqual(await identity(join(root, kept[0])), archive.resetIdentity)
  }
  // 正常初始化可写 SQLite；用原生接口回读真实设置，而不是比较整个库的字节。
  assert.equal(nativeMods(context).enabled, true)
}

export async function proveBrowserProfile(context, origin) {
  const { start, pageAt, status, enterNormal, maintenance, bookmark, quit, images } = context
  const archive = await archiveProfile(context)
  start()
  const recovery = await pageAt(1)
  await maintenance(recovery)
  assert.equal(await recovery.run('window.ssmt4Desktop.recovery'), true)
  const notPublished = pending => unchanged(status, archive, pending)
  const { expected, ids } = await provePreview(recovery, context, origin)
  await notPublished(false)
  await queueThroughWindow(recovery, { notPublished, image: images[1], ids })

  // 此编号只有产品执行监督重启后才会出现。
  const restored = await pageAt(2)
  await enterNormal(restored)
  const published = await receipt(restored, status, { image: images[2], expected })
  await bookmark(restored, false)
  assert.equal(await restored.run('localStorage.getItem("ssmt4.mod-preferences.v1")'), null, 'HTTP 偏好不能出现在 file 来源')
  await quit(restored)
  assert.equal((await status()).browserProfileRebuiltAt, published)
  assert.deepEqual((await status()).browserProfileRebuildReceipt, expected)
  proveOfflineOrigin(context, archive.profile, origin)
  await provePreserved(context, archive)
  console.log('通过：真实档案预览、取消、排队、监督重启、跨来源回读和原生数据保全。')
}
