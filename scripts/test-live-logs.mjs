// 使用真实打包页面、Electron 沙盒和 Rust 写者。X11 Cookie、临时 HOME 与调试管道仅属于本次用例。
import assert from 'node:assert/strict'
import { capture, connectDesktop, pageDriver, until } from './desktop-probe-cdp.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from './desktop-probe-display.mjs'
import { seedGame } from './game-log-probe.mjs'
import { exerciseLiveLogPerformance } from './live-log-performance.mjs'
import { enterSettings, exerciseStorageSettings } from './live-log-settings.mjs'
import { spawn } from 'node:child_process'
import { access, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const home = await mkdtemp(join(tmpdir(), 'ssmt4-log-gui-'))
const settingsOnly = process.env.SSMT4_TEST_LOG_SETTINGS_ONLY === '1'
const root = new URL('../', import.meta.url).pathname
const env = probeEnvironment(home, root)
let displayProcess, electron


// 旧、新记录均走产品日志入口。写入成功不能代替窗口实际显示。
function emit(page, name) {
  const event = {level:'WARNING', module:'ui', target:'frontend.ui', event:name, message:name}
  return page.run(`window.ssmt4Logging.write(${JSON.stringify(event)})`)
}

async function viewerTargets(cdp) {
  const {targetInfos} = await cdp('Target.getTargets')
  return targetInfos.filter(item => item.type === 'page' && item.url.endsWith('/log-viewer.html'))
}

async function openViewer(cdp, page, selector = '#open-log-viewer') {
  await page.click(selector)
  // 主页面和查看窗口均是 file: URL；只附着后者，避免读错 DOM。
  const target = await until(async () => (await viewerTargets(cdp))[0], '日志查看器窗口')
  const {sessionId} = await cdp('Target.attachToTarget', {targetId:target.targetId, flatten:true})
  return {view:pageDriver(cdp,sessionId), id:target.targetId}
}

async function inspect(view, expected, absent = []) {
  const text = 'Array.from(document.querySelectorAll("#live-log-events li"), row => row.textContent)'
  const rows = await until(async () => {
    const value = await view.run(text)
    return value.some(line => line.includes(expected)) && value
  }, '窗口中的新记录 '+expected)
  // 等真正显示了新标记才检查旧标记；空窗口不能证明没有回放。
  for (const name of absent) assert.ok(!rows.some(line => line.includes(name)), '不应回放 '+name)
  return rows.find(line => line.includes(expected))
}

const logName = /^\d{4}-\d{2}-\d{2}-\[[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\]\.log$/
const canonicalLine = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3} (DEBUG|INFO|WARNING|ERROR) \[[^\]]+\] .+$/u

async function diskLog(logs, marker) {
  // 写者可以按需创建目录；只有目录尚未出现才允许下一轮探测。
  let names
  try { names = await readdir(logs) }
  catch (cause) { if (cause.code === 'ENOENT') return; throw cause }
  for (const name of names) {
    if (!logName.test(name)) continue
    const body = await readFile(join(logs, name), 'utf8')
    if (body.includes(marker)) return { name, lines: body.split('\n') }
  }
}

async function startGame(page) {
  await page.click('.titlebar__nav a:first-child')
  await page.click('.launch-bar__game[aria-label="gui-log-probe"]')
  // 通过实际启动按钮运行游戏，覆盖生产路径而非单独调用探针。
  await page.click('.launch-bar__download:not([aria-haspopup])')
  // 首条输出已写入管道，程序仍在等待；此时还未打开日志查看器。
  await until(async () => {
    try { await access(join(home, 'ready')); return true }
    catch (cause) { if (cause.code !== 'ENOENT') throw cause }
  }, '启动按钮运行测试程序')
  await until(() => page.run(`Array.from(document.querySelectorAll('.launch-bar__actions button'))
    .some(button => button.textContent.trim() === '终止游戏' && !button.disabled)`), '可终止运行中的测试游戏')
  await capture(page, process.argv[4])
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-maintenance a[href*="log-config"]')
}

async function signalGame(marker) {
  try { await writeFile(join(home, marker), '') }
  catch (cause) { throw new Error(`无法通知测试程序到达 ${marker}`, {cause}) }
}

async function inspectHistory(view, saved, ...expected) {
  // 历史必须显示刚核对过的同一磁盘文件，并保留未被实时窗口接收的记录。
  await view.click('#show-log-history')
  const lines = await until(async () => {
    const history = await view.run(`({
      name: document.querySelector('#history-log-file')?.value,
      lines: (document.querySelector('#history-log-lines')?.textContent ?? '').split('\\n'),
    })`)
    return history.name === saved.name && expected.every(line => history.lines.includes(line)) && history.lines
  }, '规范文件名与历史日志')
  for (const marker of ['gui_before_watch', 'probe_while_closed', 'probe_second_window']) {
    assert.ok(lines.some(value => value.includes(marker)), `同一历史文件应保留 ${marker}`)
  }
}

async function exercise(cdp, page, { logs }, terminal) {
  await emit(page, 'probe_before_open')
  const initial = await until(() => diskLog(logs, 'probe_before_open'), '开窗前的磁盘记录')
  const first = await openViewer(cdp, page)
  await emit(page, 'probe_first_window')
  const frontend = await inspect(first.view, 'probe_first_window', ['probe_before_open'])
  assert.match(frontend, canonicalLine)
  assert.match(frontend, / WARNING \[frontend\.ui\] /)
  assert.deepEqual(await first.view.run(`[
    document.documentElement.lang,
    document.title,
    document.querySelector('#live-log-title')?.textContent,
    document.querySelector('#live-log-level')?.getAttribute('aria-label'),
    document.querySelector('#show-log-history')?.textContent,
  ]`), ['zh-CN', '日志查看器', '日志查看器', '按日志等级筛选', '历史日志'])
  // 连接状态是查看器内的实时元数据，失败单独走公共通知。
  assert.ok(await first.view.run(`document.querySelector('#live-log-status[role="status"]')
    ?.textContent.startsWith('接收中')`))
  // 等窗口实际销毁后再写下一条，避免误把关闭期间的记录归入旧窗口。
  await cdp('Target.closeTarget', {targetId:first.id})
  await until(async () => !(await viewerTargets(cdp)).length, '第一次窗口销毁')

  await emit(page, 'probe_while_closed')
  await startGame(page)
  await until(() => diskLog(logs, 'gui_before_watch'), '开窗前的游戏输出也使用全局文件')
  const second = await openViewer(cdp, page)
  assert.notEqual(second.id, first.id)
  await emit(page, 'probe_second_window')
  const absent = ['probe_before_open', 'probe_first_window', 'probe_while_closed', 'gui_before_watch']
  await inspect(second.view, 'probe_second_window', absent)
  await signalGame('watch-ready')
  const repeated = await inspect(second.view, 'gui_watch_ready', absent)
  assert.match(repeated, /WARNING \[application\.stdout\] warning: gui_watch_ready \*2$/)
  await signalGame('release')
  const credential = await inspect(second.view, 'error: --token=gui-test-private-value', absent)
  const game = await inspect(second.view, 'gui_after_watch', absent)
  assert.match(game, / \| at probe_frame \(fixture:1:1\)$/)
  assert.match(game, canonicalLine)
  // 错误等级来自游戏探针的 stderr 正文，不由验收脚本另行提交。
  assert.match(game, / ERROR \[/)
  // 游戏在设置页退出时也要收到一条公共错误通知；诊断号不依赖首页状态。
  const diagnosis = await until(async () => {
    const ids = await page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback'))
      .filter(el => el.checkVisibility()).flatMap(el => {
        const match = el.textContent.match(/游戏启动命令非正常退出（5）。 \\[诊断 ([a-f0-9-]{36})\\]/)
        return match ? [match[1]] : []
      })`)
    assert.ok(ids.length <= 1, '同一次启动失败只通知一次')
    return ids[0]
  }, '公共错误通知显示真实退出码和诊断号')
  // 游戏命令非零退出时仍须独立显示具体的采集异常，不能在业务错误里吞掉。
  await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback')).some(notice =>
    notice.textContent.includes('采集器未能确认已完成采集') && !notice.textContent.includes('可用空间'))`), '非零退出通知仍显示具体日志原因')

  // 实时、终端和同一磁盘文件必须逐字一致，不能由查看器另行格式化。
  const saved = await until(() => diskLog(logs, 'gui_after_watch'), '统一的会话日志文件')
  assert.equal(saved.name, initial.name)
  assert.ok(saved.lines.includes(frontend))
  assert.ok(saved.lines.includes(game))
  const args = saved.lines.find(line => line.includes('INFO [application.launch] argv[')
    && line.includes('"-windowed" "--token=gui-test-private-value"'))
  const environment = saved.lines.find(line => line.includes('INFO [application.launch] env[') && line.includes('PROBE_MODE="1"'))
  assert.ok(args, '会话文件应显示实际启动参数')
  assert.ok(environment, '会话文件应显示实际生效的环境')
  assert.ok(saved.lines.includes(repeated))
  await until(() => {
    const lines = terminal().split('\n')
    return [frontend, game, repeated, credential, args, environment].every(line => lines.includes(line))
  }, '终端中的同一批规范日志行')

  await inspectHistory(second.view, saved, game, credential, args, environment)
  // 返回 Dock 后不得再渲染同一次失败，通知消失也不影响按诊断号查日志。
  await page.click('.titlebar__nav a:first-child')
  await until(() => page.run(`Boolean(document.querySelector('.home .launch-bar'))`), '返回游戏首页')
  assert.equal(await page.run(`document.querySelector('.home').innerText.includes('游戏启动命令非正常退出')`), false)
  await until(() => diskLog(logs, `[诊断 ${diagnosis}]`), '失败回执的诊断号可在会话文件找到')
  // 从游戏编辑器打开同一个窗口，不重置正在浏览的历史或关闭编辑器。
  await page.click('.launch-bar__actions button[aria-haspopup=dialog].launch-bar__icon')
  await page.click('dialog.game-editor:modal .editor-footer .btn-primary')
  await until(() => page.run(`(() => {
    const message = document.querySelector('dialog.game-editor:modal > .el-message.app-feedback')
    if (!message?.textContent.includes('已保存到本地。')) return false
    const {x, y, width, height} = message.getBoundingClientRect()
    return message.contains(document.elementFromPoint(x + width / 2, y + height / 2))
      && document.querySelector('.editor-sync')?.textContent === '已同步'
  })()`), '游戏配置的保存消息位于原生弹窗之上，且已同步')
  await page.click('#open-game-log-viewer')
  assert.deepEqual((await viewerTargets(cdp)).map(t => t.targetId), [second.id])
  assert.ok(await page.run(`Boolean(document.querySelector('dialog.game-editor[open]'))`))
  assert.equal(await second.view.run('document.querySelector("#show-log-history").getAttribute("aria-pressed")'), 'true')
  await capture(second.view, process.argv[2])

  // 切回实时验证历史模式没有暂停取页；冷启动窗口则应另取起点。
  await emit(page, 'gui_while_history')
  await second.view.click('#show-live-logs')
  await inspect(second.view, 'gui_while_history', absent)
  await cdp('Target.closeTarget', {targetId:second.id})
  await until(async () => !(await viewerTargets(cdp)).length, '查看器退出')
  const cold = await openViewer(cdp, page, '#open-game-log-viewer')
  await emit(page, 'gui_reopened_from_game')
  await inspect(cold.view, 'gui_reopened_from_game', [...absent, 'gui_after_watch'])
  await exerciseLiveLogPerformance(page, cold.view)
}


try {
  displayProcess = await displayServer(env)
  const desktopEnv = { ...env, DISPLAY: await privateDisplay(displayProcess) }
  // 先配置临时工作区再打开窗口，避免依赖首屏已缓存的游戏名称。
  const fixture = settingsOnly ? undefined : await seedGame(env)
  electron = spawn(process.env.SSMT4_TEST_ELECTRON || 'electron',['--ozone-platform=x11','--disable-background-networking','--remote-debugging-pipe',root],{env:desktopEnv,stdio:['ignore','ignore','pipe','pipe','pipe']})
  // 失败时只附有限的宿主诊断，不把日志正文持续复制到测试终端。
  let tail = ''
  electron.stderr.setEncoding('utf8').on('data', chunk => { tail = (tail + chunk).slice(-64 * 1024) })
  electron.once('exit', code => { if (code) console.error(tail.slice(-4096)) })
  const cdp = connectDesktop(electron)
  // 窗口可能先创建 about:blank；只附着加载了打包页面的目标，以免观察早期空文档。
  const target = await until(async ()=>(await cdp('Target.getTargets')).targetInfos.find(i=>i.type==='page' && i.url.startsWith('file:')),'Electron 静态页面')
  const { sessionId } = await cdp('Target.attachToTarget',{targetId:target.targetId,flatten:true})
  const page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await enterSettings(page, home)
  await exerciseStorageSettings(page, home)
  await capture(page, process.argv[3])
  if (fixture) {
    await exercise(cdp, page, fixture, () => tail)
    console.log('通过：日志存储设置已保存并可重读；启动器和游戏共用日志，历史可读且实时重开不回放。')
  } else {
    console.log('通过：真实日志设置页显示默认值，自定义设置可保存并重读。')
  }
} finally {
  // 桌面和 Xwayland 都可能写入 Mesa 缓存；两者实际退出后才能删除临时目录。
  await stopProcess(electron)
  await stopProcess(displayProcess)
  try { await rm(home,{recursive:true,force:true}) }
  catch (cause) {
    // 清理失败本身也应使验收失败，但不能覆盖先前的页面断言。
    console.error('清理隔离的桌面测试目录失败', cause)
    process.exitCode = 1
  }
}
