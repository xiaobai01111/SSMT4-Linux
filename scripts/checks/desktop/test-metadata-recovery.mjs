// 每轮都由产品监督者拉起真实 Electron。私有 FIFO 让确认重启后的新进程也可独立附着。
import assert from 'node:assert/strict'
import { spawn, execFile } from 'node:child_process'
import { once } from 'node:events'
import { createReadStream, createWriteStream } from 'node:fs'
import { mkdir, mkdtemp, readFile, readdir, rename, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { capture, connectDesktop, pageDriver, until } from './desktop-probe-cdp.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from './desktop-probe-display.mjs'

const execute = promisify(execFile)
const home = await mkdtemp(join(tmpdir(), 'ssmt4-recovery-'))
// 所有活动配置、SQLite 原件及恢复库都从临时 HOME 派生，不触碰真实档案。
const root = fileURLToPath(new URL('../../../', import.meta.url))
const env = probeEnvironment(home, root)
const rounds = join(home, 'rounds'), config = join(home, '.SSMT4-Linux/config')
const global = join(config, 'global.conf'), db = join(config, 'ssmt4.sqlite3')
const [scenario, previewImage, confirmImage, receiptImage] = process.argv.slice(2)
let display, supervisor
const pipes = []
// 监督重启时旧的 CDP 管道可失效；每轮按新建目录重新连接。

async function prepareDisplay() {
  display = await displayServer(env)
  env.DISPLAY = await privateDisplay(display)
  env.SSMT4_ELECTRON = join(home, 'probe-electron')
  // 仅接入监督者的窗口。离线档案适配器不得等待图形测试驱动的 CDP 握手。
  const script = `#!/bin/sh
set -eu
if [ -n "\${SSMT4_BROWSER_MAINTENANCE_PROFILE-}" ]; then exec "\${SSMT4_TEST_ELECTRON:-electron}" --ozone-platform=x11 "$@"; fi
p=$(mktemp -d "$HOME/cdp.XXXXXXXX")
mkfifo -m 600 "$p/in" "$p/out"
printf '%s\\n' "$p" >> "$HOME/rounds"
# 私有 Xwayland 重启窗口时可能丢失 GPU 共享图像；本探针只验证恢复流程，不测图形加速。
exec "\${SSMT4_TEST_ELECTRON:-electron}" --ozone-platform=x11 --disable-gpu --disable-background-networking --remote-debugging-pipe "$@" 3<"$p/in" 4>"$p/out"
`
  try {
    await writeFile(env.SSMT4_ELECTRON, script, { mode: 0o700 })
    await writeFile(rounds, '', { mode: 0o600 })
  } catch (cause) {
    throw new Error('无法在临时 HOME 建立 Electron 探针入口', { cause })
  }
}

function start() {
  supervisor = spawn(env.SSMT4_HOST_BINARY, ['desktop'], { env, cwd: root, stdio: ['ignore', 'ignore', 'inherit'] })
}
async function pageAt(index) {
  // 包装器仅登记目录；真正的打包页面仍须等 Chromium 在私有管道公布目标。
  const path = await until(async () => (await readFile(rounds, 'utf8')).trim().split('\n')[index], `第 ${index + 1} 个窗口`)
  const input = createWriteStream(join(path, 'in')), output = createReadStream(join(path, 'out'))
  pipes.push(input, output)
  const cdp = connectDesktop(supervisor, [null, null, null, input, output])
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '打包页面')
  const session = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  return pageDriver(cdp, session.sessionId)
}
async function status() {
  // 通过原生状态确认报告和待办，不把页面状态误作持久化回执。
  const { stdout } = await execute(env.SSMT4_HOST_BINARY, ['ui-metadata', 'status'], { env })
  return JSON.parse(stdout)
}
async function quit(page) {
  // 先监听退出，防止 page.quit 已销毁页面后才等待监督进程。
  const ended = once(supervisor, 'exit', { signal: AbortSignal.timeout(20_000) })
  await page.run('window.ssmt4Desktop.quit()')
  assert.deepEqual(await ended, [0, null])
}
async function enterNormal(page) {
  await until(() => page.run('Boolean(document.querySelector(".titlebar__actions a[href$=\\"/settings\\"]"))'), '正常设置入口')
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
}
async function general(page) {
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-general a[href*="section=general"]')
}
async function bookmark(page, create) {
  // 使用同一个查询检查实际提交和重启后的回读，不从备份索引取收藏结果。
  await page.click('a[href$="/websites"]')
  if (create) {
    await page.click('.directory-tools button')
    await page.replaceInput('dialog[open] input[autofocus]', 'Recovery fixture')
    await page.replaceInput('dialog[open] input[type=url]', 'https://example.org/recovery')
    await page.click('dialog[open] button[type=submit]')
  }
  await until(() => page.run('document.querySelector("section[aria-labelledby=personal-heading]")?.innerText.includes("Recovery fixture")'), '已提交的收藏')
}
async function planChanges(page) {
  // 刻意选择两个方向：从可信代次还原数据库，另接受当前文件的主题。
  await page.click('[data-kind="database"][data-source="trusted"] [value="restore"]')
  await page.click('[data-kind="config-global"][data-source="trusted"] [value="accept"]')
  await page.click('#metadata-plan')
  await page.click('#metadata-confirm')
  await until(async () => (await status()).pending, '持久恢复计划')
}

async function archiveFixture() {
  // 保全真实、干净关闭的 SQLite 文件组，仅让临时 HOME 的活动位置缺失。
  const original = join(home, 'rebuild-original')
  try {
    await mkdir(original, { mode: 0o700 })
    const before = await stat(db)
    for (const file of await readdir(config)) {
      if (/^ssmt4\.sqlite3(?:-wal|-shm|-journal)?$/.test(file)) await rename(join(config, file), join(original, file))
    }
    return { original, before }
  } catch (cause) {
    throw new Error('无法在临时 HOME 保全 SQLite 夹具', { cause })
  }
}

async function proveRebuild() {
  const { original, before } = await archiveFixture()

  // 预览必须由受限启动交付，而不是探针先发 IPC 或填充页面状态。
  start()
  const recovery = await pageAt(1)
  await until(() => recovery.run('location.hash === "#/settings?section=data-recovery" && window.ssmt4Desktop.recovery'), '数据库缺失后的受限窗口')
  await until(() => recovery.run('Boolean(document.querySelector("#metadata-rebuild:enabled"))'), '可确认的重建预览')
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
  assert.equal(await recovery.run('Boolean(document.querySelector("#metadata-rebuild-receipt"))'), false)
  await assert.rejects(stat(db), { code: 'ENOENT' })
  await recovery.click('#metadata-cancel')
  await until(async () => !(await status()).pending, '已取消重建待办')

  await recovery.click('#metadata-rebuild'); await recovery.click('#metadata-confirm')
  await recovery.click('#metadata-restart'); await recovery.click('#metadata-confirm')
  const rebuilt = await pageAt(2)
  await enterNormal(rebuilt)
  // 新窗口重读持久状态；没有发布回执时即使主库出现也不算成功。
  await rebuilt.click('.titlebar__actions a[href$="/settings"]')
  await rebuilt.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
  await until(() => rebuilt.run('Boolean(document.querySelector("#metadata-rebuild-receipt"))'), '数据库发布回执')
  await capture(rebuilt, receiptImage)
  const published = await status()
  assert.equal(published.pending, false)
  assert.ok(Number.isSafeInteger(published.rebuiltAt))
  // 用卷和 inode 验证活动库确实更换，且探针移开的原件未被覆盖。
  const after = await stat(db), retained = await stat(join(original, 'ssmt4.sqlite3'))
  assert.equal(after.dev, before.dev)
  assert.equal(retained.ino, before.ino)
  assert.notEqual(after.ino, before.ino)
  await bookmark(rebuilt, false); await quit(rebuilt)
  assert.equal((await status()).rebuiltAt, published.rebuiltAt)
  console.log('通过：受限窗口显示重建预览、确认、取消、监督重启和真实发布回执。')
}

try {
  await prepareDisplay(); start()
  const first = await pageAt(0)
  await enterNormal(first); await general(first)
  await first.click('label:has(input[name="theme"][value="light"])')
  await until(async () => (await readFile(global, 'utf8')).includes('theme=light'), '已保存的外观')
  await bookmark(first, true); await quit(first)
  assert.equal((await status()).clean, true)

  if (scenario === '--rebuild') {
    await proveRebuild()
  } else {
    // 此处没有运行中的宿主；故障只落在 mkdtemp 创建的私有 HOME。
    let edited
    try {
      await rename(db, join(home, 'original.sqlite3'))
      await writeFile(db, 'damaged fixture')
      edited = (await readFile(global, 'utf8')).replace('theme=light', 'theme=system')
      await writeFile(global, edited)
    } catch (cause) {
      throw new Error('无法在临时 HOME 准备逐项还原夹具', { cause })
    }
    start()
    const recovery = await pageAt(1)
    await until(() => recovery.run('location.hash === "#/settings?section=data-recovery"'), '自动进入异常处理')
    // 取消必须保持损坏原件及外部编辑，再确认新的待办才能进入离线应用。
    await planChanges(recovery); await recovery.click('#metadata-cancel')
    await until(async () => !(await status()).pending, '已取消待办')
    assert.equal(await readFile(db, 'utf8'), 'damaged fixture')
    assert.equal(await readFile(global, 'utf8'), edited)
    await planChanges(recovery); await recovery.click('#metadata-restart'); await recovery.click('#metadata-confirm')
    // 同一监督进程重新启动 Electron，继续用普通设置和网站页检查恢复结果。
    const last = await pageAt(2)
    await enterNormal(last); await general(last)
    await until(() => last.run('document.querySelector("input[name=theme]:checked")?.value === "system"'), '接受后的主题')
    await bookmark(last, false); await quit(last)
    const final = await status()
    assert.equal(final.clean, true); assert.equal(final.mode, 'normal')
    console.log('通过：真实窗口保存、损坏检测、取消、双向恢复、监督重启和干净关闭。')
  }
} finally {
  // 管道先断开，随后结束应用和显示服务，临时现场最后删除。
  for (const pipe of pipes) pipe.destroy()
  await stopProcess(supervisor); await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
