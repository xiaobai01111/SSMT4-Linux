// 每轮都由产品监督者拉起真实 Electron。私有 FIFO 让确认重启后的新进程也可独立附着。
import assert from 'node:assert/strict'
import { spawn, execFile, execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { capture, pageDriver, until } from './desktop-probe-cdp.mjs'
import { connectRound, installProbeRuntime } from './desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from './desktop-probe-display.mjs'
import { browserProfileRecords, historicalRecords, proveBrowserProfile } from './metadata-browser-profile.mjs'
import { proveDegradedDesktop } from './metadata-degraded.mjs'
import { firstWindowScenarios } from './metadata-first-window.mjs'
import { proveRebuild } from './metadata-rebuild-window.mjs'

const execute = promisify(execFile)
const gamescopeDisplay = process.argv.includes('--gamescope-display')
const [scenario, previewImage, confirmImage, receiptImage] = process.argv.slice(2).filter(arg => arg !== '--gamescope-display')
const home = await mkdtemp(join(tmpdir(), 'ssmt4-recovery-'))
// 资源包必须来自校验通过的交付；探针不能替工作树中尚未发布的文件改写摘要。
// 所有活动配置、SQLite 原件及恢复库都从临时 HOME 派生，不触碰真实档案。
const root = fileURLToPath(new URL('../../../', import.meta.url))
const env = probeEnvironment(home, root)
const config = join(home, '.SSMT4-Linux/config')
const global = join(config, 'global.conf'), db = join(config, 'ssmt4.sqlite3')
const offline = join(home, 'offline-runs')
let display, supervisor

async function prepareDisplay() {
  if (gamescopeDisplay) {
    // 私有 DISPLAY 由同目录的 desktop-probe-headless.sh 启动。
    assert.match(process.env.DISPLAY ?? '', /^:\d+$/)
    env.DISPLAY = process.env.DISPLAY
    await mkdir(env.XDG_RUNTIME_DIR, { mode: 0o700 }).catch(cause => {
      throw new Error('无法建立 headless 窗口的私有运行目录', { cause })
    })
  } else {
    display = await displayServer(env)
    env.DISPLAY = await privateDisplay(display)
  }
  env.SSMT4_ELECTRON = await installProbeRuntime(env)
}

function start(overrides) {
  supervisor = spawn(env.SSMT4_HOST_BINARY, ['desktop'], { env: overrides ? { ...env, ...overrides } : env, cwd: root, stdio: ['ignore', 'ignore', 'inherit'] })
  return supervisor
}
async function pageAt(index) {
  const cdp = await connectRound(supervisor, env, index)
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '打包页面')
  const session = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  return pageDriver(cdp, session.sessionId)
}
async function status() {
  // 通过原生状态确认报告和待办，不把页面状态误作持久化回执。
  try {
    const { stdout } = await execute(env.SSMT4_HOST_BINARY, ['ui-metadata', 'status'], { env })
    return JSON.parse(stdout)
  } catch (cause) {
    throw new Error('无法读取桌面原生元数据报告', { cause })
  }
}
async function quit(page, expected = 0) {
  // 先监听退出，防止 page.quit 已销毁页面后才等待监督进程。
  const ended = once(supervisor, 'exit', { signal: AbortSignal.timeout(20_000) })
  // IPC 失败时也要订阅退出承诺，避免之后的超时拒绝脱离当前场景。
  const [result] = await Promise.all([ended, page.run('window.ssmt4Desktop.quit()')]).catch(cause => {
    throw new Error('未完成桌面关窗握手', { cause })
  })
  assert.deepEqual(result, [expected, null], '退出状态必须反映原生结算结果')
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
  // 比较个人区的完整集合，来源串写或额外书签不能与正确项同时通过。
  await page.click('a[href$="/websites"]')
  if (create) {
    await page.click('.directory-tools button')
    await page.replaceInput('dialog[open] input[autofocus]', 'Recovery fixture')
    await page.replaceInput('dialog[open] input[type=url]', 'https://example.org/recovery')
    await page.click('dialog[open] button[type=submit]')
  }
  const links = await until(() => page.run(`(() => {
    const links = [...document.querySelectorAll('section[aria-labelledby=personal-heading] li a')]
    return links.length && links.map(link => [link.querySelector('strong')?.textContent.trim(), link.href])
  })()`), '已提交的收藏')
  assert.deepEqual(links, [['Recovery fixture', 'https://example.org/recovery']])
}

function browserRow(report, origin, kind = 'browser-bookmarks') {
  const key = createHash('sha256').update(origin).digest('hex')
  return report.items.find(row => row.kind === kind && row.key === key && row.source === 'trusted')
}

async function registerHistoricalSource(records = historicalRecords) {
  try {
    // 领取未使用的回环端口后关闭监听；计时轮没有旧站点，也不占用开发端口。
    const server = createServer(socket => socket.destroy()).listen(0, '127.0.0.1')
    await once(server, 'listening')
    const origin = `http://127.0.0.1:${server.address().port}`
    await new Promise((resolve, reject) => {
      server.close(error => error ? reject(error) : resolve())
    })

    // 只为历史夹具提交原生首次握手，不直接写入恢复索引；file 来源由真实窗口保存。
    // 窗口可交互早于原生启动核对完成；准备历史基线必须等到正常会话的正式回执。
    const { sessionId } = await until(async () => {
      const report = await status()
      return report.mode === 'normal' && report.sessionId && report
    }, '登记 HTTP 历史来源所需的正常会话')
    const report = JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, ['ui-metadata', 'browser-observe', sessionId, origin, 'start'], {
      env, cwd: root, encoding: 'utf8', timeout: 20_000, input: JSON.stringify({ records, unreadable: [], credentials: [] }),
    }))
    for (const role of Object.keys(records)) {
      assert.equal(browserRow(report, origin, `browser-${role}`)?.state, 'consistent', `HTTP 历史来源必须登记 ${role}`)
    }
    return origin
  } catch (cause) {
    throw new Error('无法准备不可用的 HTTP 历史来源', { cause })
  }
}

async function proveStartup(origin) {
  try {
    await writeFile(offline, '')
  } catch (cause) {
    throw new Error('无法重置离线 Electron 派生记录', { cause })
  }
  const limit = 3_000
  // 从派生宿主到真实点击生效；夹具初始化和事后读取恢复报告不属于启动耗时。
  const started = performance.now()
  start()
  const page = await pageAt(1)
  const active = `document.visibilityState === 'visible' && document.hasFocus()
    && window.ssmt4Desktop?.recovery === false && window.ssmt4Desktop.databaseReady && !window.ssmt4Desktop.startupIssue`
  await until(() => page.run(active), '已显示并取得焦点的普通窗口')
  // 命中检测与鼠标输入走 CDP，不能把 DOM 存在或窗口载入当成响应。
  await page.click('.home button.launch-bar__icon[aria-haspopup="dialog"]:enabled')
  await until(() => page.run(`${active} && document.querySelector('dialog:modal #game-settings-title')
    ?.checkVisibility({ opacityProperty: true, visibilityProperty: true })`), '可见的游戏设置弹窗')
  const ms = Math.ceil(performance.now() - started)
  assert.ok(ms <= limit, `静态桌面首页响应耗时 ${ms} ms，上限 ${limit} ms`)

  // 原生状态核对不计时：活动 file 已读，已登记的 HTTP 来源未读且不可被当成删除。
  const report = await until(async () => {
    const current = await status()
    return browserRow(current, 'file://')?.state === 'consistent' && current
  }, '普通窗口异步完成当前来源的校验')
  assert.equal(report.mode, 'normal', '启动必须保持普通模式')
  assert.equal(browserRow(report, origin)?.state, 'runtime-pending', '未读历史来源不得被当作删除')
  const runs = await readFile(offline, 'utf8')
  assert.equal(runs, '', '普通启动不得派生离线浏览器')
  await quit(page)
  console.log(`通过：静态桌面从宿主启动到首页游戏设置弹窗可见 ${ms} ms（上限 ${limit} ms）。`)
}

async function maintenance(page, alreadyNormal = false) {
  if (!alreadyNormal) await enterNormal(page)
  await page.click('.titlebar__actions a[href$="/settings"]')
  await page.click('#settings-menu-maintenance a[href*="section=data-recovery"]')
}

function nativeCommand(args, input) {
  return JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, args, {
    env, cwd: root, encoding: 'utf8', input: input === undefined ? undefined : JSON.stringify(input), timeout: 15_000,
  }))
}

function saveGameProfiles() {
  // 两个真实稳定 ID 区分逐项恢复和全部覆盖。
  const games = nativeCommand(['resource-update', 'games']).slice(0, 2)
  assert.equal(games.length, 2, '恢复夹具需要两个隔离注册的游戏')
  for (const { id } of games) nativeCommand(['ui-game-profile', 'save', id], { info: { displayName: `Recovered ${id}` } })
  return games
}

async function prepareOriginal(first, profile) {
  await enterNormal(first); await general(first)
  if (scenario === '--startup') assert.equal(await first.run('window.ssmt4Desktop.resourceMissing'), false, '启动验收需要可用的资源目录')
  await first.click('label:has(input[name="theme"][value="light"])')
  // 外观是负对照：保存路径照常工作，但不应被填进关键数据的恢复候选。
  await until(async () => (await readFile(global, 'utf8')).includes('theme=light'), '已保存的外观')
  await bookmark(first, true)
  // 在普通会话关闭前建立历史基线；隔离的档案重建需要核对两个 HTTP 角色。
  const historical = scenario === '--startup' || profile ? await registerHistoricalSource(profile ? browserProfileRecords : undefined) : null
  await quit(first)
  // 历史来源尚未全部核对，不要求启动夹具的关闭回执声称干净一致。
  if (!historical) assert.equal((await status()).clean, true)
  return historical
}

async function exercise() {
  // 只检查发布的来源清单已就位；不为当前工作树生成摘要。
  await stat(join(root, 'resource/resource/sources.toml')).catch(cause => {
    throw new Error('桌面恢复探针需要已发布的来源清单', { cause })
  })
  await prepareDisplay()
  const context = { home, root, env, config, global, db, start, pageAt, enterNormal, maintenance,
    quit, status, bookmark, nativeCommand, saveGameProfiles, capture, previewImage, images: [previewImage, confirmImage, receiptImage] }
  if (scenario === '--startup-rescue') {
    // 救援分支需要自行统计所有宿主尝试，不能让入口预先派生普通窗口。
    const { proveStartupRescue } = await import('./metadata-startup-rescue.mjs')
    return proveStartupRescue(context)
  }
  if (scenario === '--exception-actions') {
    // 游戏安装夹具先使用私有下载宿主，释放锁后才打开真实窗口。
    const { proveExceptionActions } = await import('./metadata-exception-actions.mjs')
    return proveExceptionActions(context)
  }
  start()
  const first = await pageAt(0)
  const run = firstWindowScenarios.get(scenario)
  if (run) return run(first, context)
  return exerciseAfterBaseline(first, context)
}

async function exerciseAfterBaseline(first, context) {
  const profile = ['--browser-profile', '--browser-reset'].includes(scenario)
  const historical = await prepareOriginal(first, profile)
  if (scenario === '--browser-compensation') {
    const { proveBrowserCompensation } = await import('./metadata-browser-compensation.mjs')
    return proveBrowserCompensation({ ...context, image: previewImage })
  }
  if (profile) return proveBrowserProfile({ ...context, reset: scenario === '--browser-reset' }, historical)
  if (historical) return proveStartup(historical)
  if (scenario === '--rebuild') return proveRebuild(context)
  return proveDegradedDesktop(context)
}

const failures = []
try { await exercise() } catch (cause) { failures.push(cause) }

// 保留验收失败；清理错误不能盖掉先前的超限或回归断言。
// 宿主退场仍可能写入关闭回执，显示服务与临时 HOME 必须保留到那之后。
for (const [process, label] of [[supervisor, '桌面宿主'], [display, '私有显示服务']]) {
  try { await stopProcess(process) } catch (cause) {
    failures.push(new Error(`无法清理${label}`, { cause }))
  }
}
try {
  await rm(home, { recursive: true, force: true })
} catch (cause) {
  failures.push(new Error('无法删除桌面探针的临时 HOME', { cause }))
}
if (failures.length === 1) throw failures[0]
if (failures.length) throw new AggregateError(failures, '桌面探针验收或清理失败')
