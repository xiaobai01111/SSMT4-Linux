// 真实开关、撤销按钮、IPC 和原生清理器；只在独立 HOME 放置任务及用户文件。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import { capture, pageDriver, until } from './desktop-probe-cdp.mjs'
import { probeWindow } from './desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from './desktop-probe-display.mjs'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const home = await mkdtemp(join(tmpdir(), 'ssmt4-migoto-cleanup-'))
const env = probeEnvironment(home, root)
const helper = (args, input) => execFileSync(env.SSMT4_HOST_BINARY, args, { cwd: root, env, input, encoding: 'utf8' })
const toggle = '.migoto-settings input[role="switch"]'
let display, electron

try {
  display = await displayServer(env)
  env.DISPLAY = await privateDisplay(display)
  helper([])
  const { active } = JSON.parse(helper(['ui-storage']))
  // 即使设置有误，夹具也不能向临时 HOME 以外的布局写入。
  assert.equal(active.data, join(home, '.SSMT4-Linux'))
  assert.equal(active.config, join(active.data, 'config'))
  const { importers } = JSON.parse(helper(['ui-migoto', 'save'], '{"enabled":true}'))
  assert.ok(importers[0]?.gameId, '桌面验收需要分发资源中的游戏导入器')
  // 安装登记使旧目录确实属于待清理任务；仅放个人文件不会走到部署回收。
  const db = new DatabaseSync(join(active.config, 'ssmt4.sqlite3'))
  try {
    db.prepare("INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256) VALUES(?,301,'probe','test','test','1','game.exe',printf('%064d',0))").run(importers[0].gameId)
  } finally { db.close() }
  const legacy = join(active.data, '3DMigoto', '301')
  await mkdir(legacy, { recursive: true, mode: 0o700 })
  // 不能把未知的个人配置当成可重建的部署文件删除。
  const original = join(legacy, 'personal.ini')
  await writeFile(original, 'personal settings', { flag: 'wx' })

  const { child, cdp } = await probeWindow(root, env)
  electron = child
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '真实桌面窗口')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  const page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await until(() => page.run('Boolean(document.querySelector(\'.titlebar__actions a[href$="/settings"]\'))'), '设置入口')
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-resources a[href*="section=3dmigoto"]')
  await until(() => page.run(`document.querySelector('${toggle}')?.checked`), '已启用的开关')
  await page.click(toggle)
  // 两个操作都要给出各自可读的诊断，而非复用早先通知。
  const warning = previous => until(() => page.run(`Array.from(document.querySelectorAll('.el-notification'))
    .map(node => node.checkVisibility() && node.getBoundingClientRect().right <= innerWidth && node.innerText)
    .find(text => text && text.includes('无法安全移除 3DMigoto 部署')
      && text.includes('诊断') && text !== ${JSON.stringify(previous)})`), '本次操作的保留提示及诊断编号')
  const first = await warning('')
  assert.equal(await page.run(`document.querySelector('${toggle}').checked`), true)
  // 阻止清理后可从全局开关转到单任务，另行尝试撤销。
  await page.click('.migoto-settings button[id$="-nav-resources"]')
  await page.click('.deploy-actions .btn-error')
  await warning(first)
  // IPC 回读和磁盘字节共同确认部署仍然可用。
  const result = JSON.parse(helper(['ui-migoto', 'read']))
  assert.equal(result.enabled, true)
  assert.ok(result.importers.find(row => row.taskId === '301')?.deployment)
  assert.equal(await readFile(original, 'utf8'), 'personal settings')
  await capture(page, process.argv[2])
  console.log('真实 Electron：关闭全局开关与显式撤销各收到保留原因；开关、部署和原生状态相符，用户文件字节不变。')
} finally {
  await stopProcess(electron)
  await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
