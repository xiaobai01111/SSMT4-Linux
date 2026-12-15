// 使用真实打包页面、Electron 沙盒和 Rust 写者。X11 Cookie、临时 HOME 与调试管道仅属于本次用例。
import assert from 'node:assert/strict'
import { capture, pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { probeWindow } from '../common/desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'
import { seedGame, verifyGameNamespaces, verifyRawLogs } from './game-log-probe.mjs'
import { exerciseLiveLogPerformance } from './live-log-performance.mjs'
import { exerciseInterruption } from './live-log-interruption.mjs'
import { enterSettings, exerciseStorageSettings } from './live-log-settings.mjs'
import { access, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const home = await mkdtemp(join(tmpdir(), 'ssmt4-log-gui-'))
const settingsOnly = process.env.SSMT4_TEST_LOG_SETTINGS_ONLY === '1'
const root = new URL('../../../', import.meta.url).pathname
const env = probeEnvironment(home, root)
const launchButton = '.launch-bar__download:not([aria-haspopup])'
let displayProcess, electron


// 旧、新记录均走产品日志入口。写入成功不能代替窗口实际显示。
function emit(page, name) {
  const event = {level:'WARNING', module:'ui', target:'frontend.ui', event:name, message:name}
  return page.run(`window.ssmt4Logging.write(${JSON.stringify(event)})`)
}

async function viewerTargets(cdp) {
  const {targetInfos} = await cdp('Target.getTargets')
  return targetInfos.filter(item => item.type === 'page' && item.url.endsWith('/logViewer/index.html'))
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

async function verifyPageFeedback(logs) {
  // 操作和提示必须在未打开查看器时就已写盘，而不是由测试直接提交事件。
  const expected = [
    ['INFO', '日志设置已保存。'], ['WARNING', '已保存的自动清理策略将在下次启动时生效。'],
    ['ERROR', 'GitHub 令牌须为 1 至 256 个字符，仅可使用英文字母、数字、下划线或连字符。'],
  ]
  for (const [level, text] of expected) {
    const marker = `${level} [frontend.ui] ${text}`
    const saved = await until(() => diskLog(logs, marker), `页面反馈落盘：${text}`)
    assert.equal(saved.lines.filter(line => line.includes(marker)).length, 1)
    assert.ok(!saved.lines.some(line => line.includes('[frontend.ui]') && /invalid token|fixture_token/.test(line)))
  }
  await until(() => diskLog(logs, 'INFO [frontend.router] 页面导航：home → settings'), '已完成的页面导航落盘')
}

async function startGame(page) {
  await page.click('.titlebar__nav a:first-child')
  await page.click('.launch-bar__game[aria-label="gui-log-probe"]')
  // 通过实际启动按钮运行游戏，覆盖生产路径而非单独调用探针。
  await page.click(launchButton)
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
  assert.match(await view.run(`document.querySelector('#live-log-policy').innerText`), /不修改原文件/)
  for (const marker of ['gui_before_watch', 'probe_while_closed', 'probe_second_window']) {
    assert.ok(lines.some(value => value.includes(marker)), `同一历史文件应保留 ${marker}`)
  }
}

async function disableRawCapture(page) {
  // 游戏已经启动；关闭后不应影响本次管道，只影响随后创建的会话。
  await page.click('#log-storage-rawGameCapture:checked')
  await page.click('#log-storage-save')
  await until(() => page.run(`Boolean(document.querySelector('#log-storage-save:enabled'))`), '等待保存关闭原始捕获')
}

function gameFailure(page, previous) {
  // 第二次退出也要有新的诊断号，不能把仍显示的旧提示当作新游戏已退出。
  return until(async () => {
    const ids = await page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback'))
      .filter(el => el.checkVisibility()).flatMap(el => {
        const match = el.textContent.match(/游戏启动命令非正常退出（5）。 \\[诊断 ([a-f0-9-]{36})\\]/)
        return match ? [match[1]] : []
      })`)
    const fresh = ids.filter(id => id !== previous)
    assert.ok(fresh.length <= 1, '同一次启动失败只通知一次')
    return fresh[0]
  }, '公共错误通知显示真实退出码和诊断号')
}

async function exercise(cdp, page, { logs, id }, terminal) {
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
  await verifyGameNamespaces(env, electron.pid)
  await disableRawCapture(page)
  await until(() => diskLog(logs, 'gui_before_watch'), '开窗前的游戏输出也使用全局文件')
  const second = await openViewer(cdp, page)
  assert.notEqual(second.id, first.id)
  await emit(page, 'probe_second_window')
  const absent = ['probe_before_open', 'probe_first_window', 'probe_while_closed', 'gui_before_watch']
  await inspect(second.view, 'probe_second_window', absent)
  await signalGame('watch-ready')
  const repeated = await inspect(second.view, 'gui_watch_ready', absent)
  assert.match(repeated, /INFO \[graphics\.vulkan\.loader\] .*gui_watch_ready\.json \*2$/)
  await signalGame('release')
  const credential = await inspect(second.view, 'ERROR [application.stderr] error: --token=gui-test-private-value', absent)
  const game = await inspect(second.view, 'gui_after_watch', absent)
  assert.match(game, /INFO \[graphics\.vulkan\.loader\] .*gui_after_watch\.json$/)
  assert.match(game, canonicalLine)
  assert.match(credential, /probe_frame \(\/fixture\/gui-private-env-value\.js:1:1\)/)
  // 游戏在设置页退出时也要收到一条公共错误通知；诊断号不依赖首页状态。
  const diagnosis = await gameFailure(page)
  // 游戏命令非零退出时仍须独立显示具体的采集异常，不能在业务错误里吞掉。
  await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback')).some(notice =>
    notice.textContent.includes('采集器未能确认已完成采集') && notice.textContent.includes('原始游戏日志未能完整保存')
    && !notice.textContent.includes('可用空间'))`), '非零退出通知区分原始日志和统一采集的完整性')

  // 实时、终端和同一磁盘文件必须逐字一致，不能由查看器另行格式化。
  const saved = await until(() => diskLog(logs, 'gui_after_watch'), '统一的会话日志文件')
  assert.equal(saved.name, initial.name)
  assert.ok(saved.lines.includes(frontend))
  assert.ok(saved.lines.includes(game))
  const args = saved.lines.find(line => line.includes('INFO [application.launch] argv[')
    && line.includes('"-windowed" "--token=gui-test-private-value"'))
  const environment = ['PROBE_MODE="1"', 'GUI_SESSION_TOKEN="gui-private-env-value"'].map(value =>
    saved.lines.find(line => line.includes('INFO [application.launch] env[') && line.includes(value)))
  assert.ok(args, '会话文件应保留实际启动参数')
  assert.ok(environment.every(Boolean), '会话文件应保留实际环境值')
  assert.ok(saved.lines.includes(repeated))
  await until(() => {
    const lines = terminal().split('\n')
    return [frontend, game, repeated, credential, args, ...environment].every(line => lines.includes(line))
  }, '终端中的同一批规范日志行')

  await inspectHistory(second.view, saved, frontend, game, repeated, credential, args, ...environment)
  // 返回 Dock 后不得再渲染同一次失败，通知消失也不影响按诊断号查日志。
  await page.click('.titlebar__nav a:first-child')
  await until(() => page.run(`Boolean(document.querySelector('.home .launch-bar'))`), '返回游戏首页')
  assert.equal(await page.run(`document.querySelector('.home').innerText.includes('游戏启动命令非正常退出')`), false)
  const failed = await until(() => diskLog(logs, `[诊断 ${diagnosis}]`), '失败回执的诊断号可在会话文件找到')
  assert.ok(!failed.lines.some(line => line.includes('[frontend.ui]') && line.includes(diagnosis)), '已编号的宿主故障不因反馈再报一次')
  await page.click(launchButton)
  await gameFailure(page, diagnosis)
  const burst = await until(() => diskLog(logs, 'gui_after_capture_disabled'), '关闭原始捕获后仍交付统一日志')
  assert.ok(burst.lines.some(line => line.endsWith('INFO [application.stdout] gui-private-env-value')),
    '关闭原始捕获后，统一日志仍显示实际输出')
  const numbers = burst.lines.flatMap(line => line.match(/INFO \[graphics\.vulkan\.loader\] .*\/gui_game_burst_(\d+)\.json$/)?.slice(1).map(Number) ?? [])
  assert.deepEqual(numbers, Array.from({ length: 96 }, (_, i) => i + 1), '实际游戏突发输出逐条落盘，不缺号、不重号且同级有序')
  await verifyRawLogs(logs)
  // 从游戏编辑器打开同一个窗口，不重置正在浏览的历史或关闭编辑器。
  await page.click('.launch-bar__actions button[aria-haspopup=dialog].launch-bar__icon')
  // 已同步时不提交空写入。真实编辑后同时验证保存日志和宿主保留的未知字段。
  await until(() => page.run(`document.querySelector('dialog.game-editor:modal .editor-sync')?.textContent === '已同步'`), '游戏配置读取完成')
  assert.equal(await page.run(`document.querySelector('dialog.game-editor:modal .editor-footer .btn-primary').disabled`), true)
  await page.click('dialog.game-editor:modal details.editor-section:has(#draft-config-name) > summary')
  await page.replaceInput('#draft-config-name', 'updated-probe')
  await page.click('dialog.game-editor:modal .editor-footer .btn-primary')
  await until(() => page.run(`(() => {
    const message = document.querySelector('dialog.game-editor:modal > .el-message.app-feedback')
    if (!message?.textContent.includes('游戏配置已保存。')) return false
    const {x, y, width, height} = message.getBoundingClientRect()
    return message.contains(document.elementFromPoint(x + width / 2, y + height / 2))
      && document.querySelector('.editor-sync')?.textContent === '已同步'
  })()`), '游戏配置的保存消息位于原生弹窗之上，且已同步')
  await until(() => diskLog(logs, 'INFO [frontend.ui] 游戏配置已保存。'), '游戏配置收到保存回执后落盘')
  const profile = await page.run(`window.ssmt4Desktop.gameProfiles.read(${JSON.stringify(id)})`)
  assert.deepEqual(profile.value.info, { displayName: 'gui-log-probe', configName: 'updated-probe', extension: 'keep' })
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
  if (fixture) await exerciseInterruption(probeEnvironment(await mkdtemp(join(home, 'writer-')), root), diskLog)
  const { child, cdp } = await probeWindow(root, desktopEnv, 'pipe')
  electron = child
  // 失败时只附有限的宿主诊断，不把日志正文持续复制到测试终端。
  let tail = ''
  electron.stderr.setEncoding('utf8').on('data', chunk => { tail = (tail + chunk).slice(-64 * 1024) })
  electron.once('exit', code => { if (code) console.error(tail.slice(-4096)) })
  // 窗口可能先创建 about:blank；只附着加载了打包页面的目标，以免观察早期空文档。
  const target = await until(async ()=>(await cdp('Target.getTargets')).targetInfos.find(i=>i.type==='page' && i.url.startsWith('file:')),'Electron 静态页面')
  const { sessionId } = await cdp('Target.attachToTarget',{targetId:target.targetId,flatten:true})
  const page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await enterSettings(page, home)
  // 让真实页面报告异步异常，不用直接调用日志桥冒充异常采集。
  await page.run(`setTimeout(() => { throw new Error('gui_uncaught_probe') }, 0); true`)
  const uncaught = await until(() => diskLog(join(home, '.SSMT4-Linux', 'logs'), 'gui_uncaught_probe'), '未捕获页面异常落盘')
  assert.equal(uncaught.lines.filter(line => line.includes('ERROR [frontend.exception]') && line.includes('gui_uncaught_probe')).length, 1)
  await exerciseStorageSettings(page, home)
  await verifyPageFeedback(join(home, '.SSMT4-Linux', 'logs'))
  await capture(page, process.argv[3])
  if (fixture) {
    await exercise(cdp, page, fixture, () => tail)
    console.log('通过：实际游戏收到原参数和环境；终端、实时、会话文件和受管历史显示真实日志，私有原始输出逐字一致。')
  } else {
    console.log('通过：真实日志设置页显示默认值，自定义设置可保存并重读。')
  }
} finally {
  // 桌面和虚拟显示服务都退出后才能删除临时目录。
  await stopProcess(electron)
  await stopProcess(displayProcess)
  try { await rm(home,{recursive:true,force:true}) }
  catch (cause) {
    // 清理失败本身也应使验收失败，但不能覆盖先前的页面断言。
    console.error('清理隔离的桌面测试目录失败', cause)
    process.exitCode = 1
  }
}
