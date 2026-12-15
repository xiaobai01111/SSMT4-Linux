// 真实 Mod 页、Electron IPC 和 Rust 登记；不启动游戏，也不打开真实用户档案。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import { capture, pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { probeWindow } from '../common/desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const home = await mkdtemp(join(tmpdir(), 'ssmt4-mod-body-'))
const env = probeEnvironment(home, root)
const helper = (args, input) => JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, args, { cwd: root, env, input, encoding: 'utf8' }))
const modTab = '.titlebar__nav a[href$="/mods"]'
const localPanel = '.local-mods'
const refusal = 'The requested Mod operation was blocked; existing files were left unchanged.'
const ini = '[TextureOverrideGameBody]\nhash = 12345678\n'
let display, electron

async function fixture() {
  helper(['storage-bootstrap'])
  const { active } = helper(['ui-storage'])
  // 先确认活动布局，再登记测试安装；资源要使用真实宿主加载的游戏。
  assert.equal(active.data, join(home, '.SSMT4-Linux'))
  assert.equal(active.config, join(active.data, 'config'))
  const games = helper(['resource-update', 'games'])
  const { importers } = helper(['ui-migoto', 'read'])
  const assigned = importers.find(row => games.some(game => game.id === row.gameId)
    && row.capabilities?.some(item => item.workspace === 'dx11'))
  const game = games.find(({ id }) => assigned?.gameId === id)
  assert.ok(game, '隔离游戏库需要至少一款带 3DMigoto 导入器的登记游戏')
  // 通过安装登记和磁盘回执建立真实本体，不能只用同名的未登记目录。
  const receipt = { jobId: 301, gameId: game.id, folder: 'Mod', channel: 'test', quality: 'test', version: '1', entry: 'game.exe', planSha256: '0'.repeat(64) }
  const db = new DatabaseSync(join(active.config, 'ssmt4.sqlite3'))
  try {
    db.prepare(`INSERT INTO game_installations (job_id,game_id,folder,channel,quality,version,entry,plan_sha256)
      VALUES (?,?,?,?,?,?,?,?)`).run(...Object.values(receipt))
  } finally { db.close() }
  const task = join(active.data, 'Game', String(receipt.jobId))
  const body = join(task, receipt.folder)
  await mkdir(body, { recursive: true, mode: 0o700 })
  await mkdir(join(task, 'Prefix'), { mode: 0o700 })
  await writeFile(join(task, '.ssmt4-game.json'), JSON.stringify(receipt), { flag: 'wx', mode: 0o600 })
  await writeFile(join(body, receipt.entry), 'synthetic game body', { flag: 'wx' })
  // 游戏文件故意长得像 Mod；普通扫描不得把它列为可管理条目。
  await writeFile(join(body, 'desktop-body.ini'), ini, { flag: 'wx' })
  // 显式分配后才会扫描目录。即使关闭启动加载，游戏正文也必须受到保护。
  const migotoMode = assigned.capabilities.find(item => item.workspace === 'dx11').mode
  helper(['ui-game-profile', 'save', game.id], JSON.stringify({ launch: { migotoMode, migotoEnabled: false } }))
  helper(['ui-preferences', 'language', 'en'])
  helper(['ui-preferences', 'home-games', 'select', game.id])
  return { game, task, body }
}

// 右侧被裁掉的提示不算用户可见，也不能漏掉关联原生日志的诊断号。
async function warning(page, previous = '') {
  return until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback'))
    .map(node => node.checkVisibility() && node.getBoundingClientRect().right <= innerWidth && node.innerText)
    .find(text => text && text.includes(${JSON.stringify(refusal)})
      && /\\[诊断 [0-9a-f-]{36}\\]/i.test(text) && text !== ${JSON.stringify(previous)})`), '本次冲突的英文说明和原生诊断号')
}

try {
  display = await displayServer(env)
  env.DISPLAY = await privateDisplay(display)
  const { game, task, body } = await fixture()
  const { child, cdp } = await probeWindow(root, env)
  electron = child
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '真实桌面窗口')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  const page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await until(() => page.run(`Boolean(document.querySelector(${JSON.stringify(modTab)}))`), 'Mod 页入口')
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
  await page.click(modTab)
  const first = await warning(page)
  assert.match(first, /To play, launch the game without Mods\./)
  // 列表拒绝后不能虚构空计数、部署路径或可管理的条目。
  assert.equal(await page.run('document.querySelector(".game-picker button[aria-current]").value'), game.id)
  assert.equal(await page.run(`document.querySelector('${localPanel} .empty-state h3')?.textContent.trim()`), 'Local Mod list unavailable')
  assert.deepEqual(await page.run(`Array.from(document.querySelectorAll('.stat-cell:is([data-tone="loaded"], [data-tone="disabled"]) dd'), node => node.innerText)`), ['Unknown', 'Unknown'])
  assert.equal(await page.run(`Boolean(document.querySelector('.sidebar-path, .local-mods .segmented-group small'))`), false)
  assert.equal(await page.run(`Boolean(document.querySelector('${localPanel} .mod-row'))`), false)

  // 真实的打开按钮必须拿到另一个拒绝回执，不能仅复用首次扫描的提示。
  await page.click(`${localPanel} .mod-actions .open-folder`)
  await warning(page, first)
  // 同时检查任务目录的完整集合和本体内容，覆盖移动与覆盖两种冲突。
  assert.deepEqual((await readdir(task)).sort(), ['.ssmt4-game.json', 'Mod', 'Prefix'])
  assert.equal(await readFile(join(body, 'desktop-body.ini'), 'utf8'), ini)
  assert.equal(await readFile(join(body, 'game.exe'), 'utf8'), 'synthetic game body')
  await capture(page, process.argv[2])
  console.log('真实 Electron：本地列表与打开操作均拒绝把登记本体识别为 Mod；英文说明、诊断号和原件保留。')
  // 宿主关闭前仍可能访问档案，必须保留显示和 HOME。
} finally {
  await stopProcess(electron)
  await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
