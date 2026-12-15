// 真实开关、撤销按钮、IPC 和原生清理器；只在独立 HOME 放置任务及用户文件。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import { capture, pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { probeWindow } from '../common/desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const home = await mkdtemp(join(tmpdir(), 'ssmt4-migoto-cleanup-'))
const env = probeEnvironment(home, root)
const helper = (args, input) => execFileSync(env.SSMT4_HOST_BINARY, args, { cwd: root, env, input, encoding: 'utf8' })
const toggle = '.migoto-settings > header input[role="switch"]'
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
  const multi = importers.findIndex(entry => entry.capabilities.some(item => item.mode === 'overtone')
    && entry.capabilities.some(item => item.mode === 'dx11'))
  assert.ok(multi >= 0, '桌面验收需要同时登记 XXMI 和 Overtone 的游戏')
  const loaderGame = importers[multi].gameId
  // 安装登记使旧目录确实属于待清理任务；仅放个人文件不会走到部署回收。
  const db = new DatabaseSync(join(active.config, 'ssmt4.sqlite3'))
  try {
    const install = db.prepare(`INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
      VALUES(?,?,?,'test','test','1','game.exe',printf('%064d',0))`)
    install.run(importers[0].gameId, 301, 'probe')
    // 第二个任务只用于跨加载器预检，不提供可部署的文件。
    if (multi !== 0) install.run(loaderGame, 302, 'loader')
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
  await page.click('#settings-menu-experimental a[href*="section=mod-management"]')
  await until(() => page.run(`document.querySelector('${toggle}')?.checked`), '已启用的开关')
  // 加载器同页提供基础设置、组件和部署，侧栏没有独立的 3DMigoto 页面。
  await until(() => page.run("Boolean(document.querySelector('.basic-options select'))"), 'DX 版本')
  assert.equal(await page.run("document.querySelectorAll('.component-table, .deployment-summary').length"), 2)
  assert.equal(await page.run(`document.querySelectorAll('.manager-sidebar a[href*="section=3dmigoto"]').length`), 0)
  assert.equal(await page.run("document.querySelectorAll('.migoto-settings dialog[open]').length"), 0)
  // 隔离 HOME 可能产生临时档案提示。先等它自行退场，防止调整窗口时鼠标悬停在通知上，
  // 暂停倒计时并挡住右上角的真实开关。后续清理提示保留原状，逐条检查诊断号。
  await until(() => page.run("!document.getElementById('data-recovery-startup')"), '临时档案提示退场')
  const list = '#settings-mod-games .game-list button'
  await page.click(list + ':nth-child(' + (multi + 1) + ')')
  const selected = JSON.stringify(loaderGame)
  await until(() => page.run(`document.querySelector('.game-heading h3')?.textContent === ${JSON.stringify(importers[multi].gameName)}`), '多管理器游戏')
  for (const section of ['xxmi', 'overtone']) {
    assert.ok(await page.run(`document.querySelector('.manager-sidebar a[href*="section=${section}"]')?.href.includes(${selected})`))
  }
  // 通知内容可能先于退场动画移除，截图要等浮层完全离开游戏设置。
  if (process.argv[3]) await until(() => page.run("!document.querySelector('.el-notification')"), '临时档案通知已移除')
  await capture(page, process.argv[3])
  // 在真实设置侧栏旁切换宽度，排除工作区被裁掉或同时显示两种游戏选择器。
  const sizes = [[1440, 800], [1440, 900], [1440, 1080], [1440, 1200], [1280, 720], [1024, 768], [800, 800], [640, 400]]
  for (const [width, height] of sizes) {
    await page.command('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false })
    const layout = await page.run(`(() => {
      const visible = selector => Boolean(document.querySelector(selector)?.checkVisibility())
      const elements = ['#settings-mod-games', '.manager-sidebar', '.manager-content', '.game-workspace', '.unified-workspace', '.basic-options', '.bridge-program', '.component-table', '.workspace-footer']
      const overflow = elements.filter(selector => {
        const node = document.querySelector(selector)
        return node.scrollWidth > node.clientWidth + 1
      })
      // 管理器要在内容区内竖排，缩窄窗口也不能回到设置面板上方。
      const links = Array.from(document.querySelectorAll('.manager-sidebar a'), link => link.getBoundingClientRect())
      const panel = document.querySelector('.game-workspace').getBoundingClientRect()
      const sidebar = links.length >= 2 && links.every((link, i) => link.width > 0 && link.right <= panel.left
        && link.left === links[0].left && (!i || link.top >= links[i - 1].bottom))
      const content = document.querySelector('.settings__content')
      // 极小窗口允许滚动，滚到底后检查最后一个按钮本身，避免只验证空容器的尺寸。
      content.scrollTop = content.scrollHeight
      const rows = Array.from(document.querySelectorAll('.more-options button'), button => button.getBoundingClientRect())
      const gap = document.querySelector('.workspace-footer').getBoundingClientRect().top - rows.at(-1).bottom
      const stacked = rows.length === 3 && rows.every((row, index) => !index || row.top >= rows[index - 1].bottom)
      return { sidebar, list: visible('#settings-mod-games .game-list'), picker: visible('.game-picker'), overflow, gap, stacked, scroll: content.scrollTop }
    })()`)
    assert.ok(layout.list && !layout.picker, '游戏选择只在设置侧栏显示一次')
    assert.ok(layout.sidebar, `${width}×${height} 下管理器应位于游戏设置左侧的内部侧栏`)
    assert.deepEqual(layout.overflow, [], `窗口宽度 ${width} 下有横向溢出`)
    assert.ok(layout.stacked, '三个入口必须依次纵向排列')
    assert.ok(layout.gap >= 0 && layout.gap <= 32, `${width}×${height} 下入口距操作栏 ${layout.gap}px`)
    if (width >= 1024) assert.ok(layout.scroll <= 1, `${width}×${height} 下基础设置布局不应需要滚动`)
  }
  // 最小窗口下页脚依然固定，实际点中最后一项才能证明它没有被遮挡。
  await page.click('.more-options button:last-child')
  await page.click('.migoto-dialog[open] header button')
  await page.command('Emulation.clearDeviceMetricsOverride', {})
  // 使用真实指针打开常用弹窗；每次关闭后才允许操作下一项。
  await page.click('.more-options button:first-child')
  await page.click('.migoto-dialog[open] header button')
  await page.click('.manager-sidebar a[href*="section=overtone"]')
  await until(() => page.run("document.querySelector('.mode-button')?.textContent.includes('Overtone')"), 'Overtone 加载器')
  assert.equal(await page.run("document.querySelectorAll('.basic-options select, .bridge-program, .component-table').length"), 3)
  // 模拟另一个窗口刚启用了 XXMI。目标依赖不满足时，取消不能清理或改写原档案。
  const launch = { migotoEnabled: true, migotoMode: 'dx11', forceRenderer: true }
  const profile = JSON.stringify({ launch })
  helper(['ui-game-profile', 'save', loaderGame], profile)
  await page.click('.game-heading input')
  await until(() => page.run("Boolean(document.querySelector('.migoto-enable[open] .switch-warning'))"), '切换确认')
  const prompt = await page.run("document.querySelector('.switch-warning').textContent")
  assert.match(prompt, /XXMI.*Overtone.*是否继续/)
  await until(() => page.run("Boolean(document.querySelector('.enable-actions .btn-outline'))"), '缺失依赖后可重新检测')
  assert.ok(await page.run("document.querySelector('.enable-confirm').disabled"))
  await capture(page, process.argv[4])
  await page.click('.enable-cancel')
  const retained = JSON.parse(helper(['ui-game-profile', 'read', loaderGame]))
  assert.deepEqual(retained.launch, launch)
  await page.click(list + ':first-child')
  await until(() => page.run(`document.querySelector('.game-heading h3')?.textContent === ${JSON.stringify(importers[0].gameName)}`), '恢复第一款游戏的设置')
  await until(() => page.run("Boolean(document.querySelector('.component-table tbody tr'))"), 'XXMI 组件列表')
  assert.equal(await page.run("document.querySelectorAll('.bridge-program, .more-options, .injection-row').length"), 3)
  await page.click('.component-table tbody tr:first-child button')
  await page.click('.migoto-dialog[open] header button')
  await page.click(toggle)
  await page.click('.migoto-dialog[open] footer .btn-error')
  // 两个操作都要给出各自可读的诊断，而非复用早先通知。
  const warning = previous => until(() => page.run(`Array.from(document.querySelectorAll('.el-notification'))
    .map(node => node.checkVisibility() && node.getBoundingClientRect().right <= innerWidth && node.innerText)
    .find(text => text && text.includes('无法安全移除 3DMigoto 部署')
      && text.includes('诊断') && text !== ${JSON.stringify(previous)})`), '本次操作的保留提示及诊断编号')
  const first = await warning('')
  assert.equal(await page.run(`document.querySelector('${toggle}').checked`), true)
  // 阻止清理后可从全局开关转到单任务，另行尝试撤销。
  await page.click('.deployment-summary button')
  await page.click('.migoto-dialog[open] .deploy-actions .btn-error')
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
