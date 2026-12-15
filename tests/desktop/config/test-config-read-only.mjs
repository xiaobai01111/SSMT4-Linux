// AC-015：在同一真实挂载上切换读写状态，不用 chmod 或故障注入代替 EROFS。
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdir, readFile, readdir, stat, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import { pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { gamescopeDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'
import { configFields, requirePackagedPage } from '../common/desktop-probe-files.mjs'
import { connectRound, installProbeRuntime } from '../common/desktop-probe-window.mjs'

// 脚本不直接使用调用者桌面；外层命令提供私有显示和用户／挂载命名空间。
assert.equal(process.argv[2], '--gamescope-display', 'Use test-config-read-only-headless.sh')
assert.notEqual(process.getuid(), 0)
const root = fileURLToPath(new URL('../../../', import.meta.url)), home = process.env.HOME
assert.equal(home, '/tmp/home', 'The probe requires the disposable headless HOME')
await requirePackagedPage(root)
const env = { ...probeEnvironment(home, root), DISPLAY: gamescopeDisplay(), SSMT4_RUNTIME_NODE: process.execPath }
const locale = JSON.parse(await readFile(join(root, 'locales/en.json'), 'utf8'))
const volume = join(home, 'config-volume'), config = join(volume, 'config'), games = join(config, 'games')
const game = join(games, 'fixture.conf'), log = join(config, 'log-storage.json'), token = join(config, 'github.token')
const indexPath = join(home, '.SSMT4-Linux/Metadata/index.sqlite3')
// bwrap 仍需在自己的用户命名空间建立私有档案；业务进程本身不能持有能力。
const caps = ['--inh-caps=-all', '--ambient-caps=-all', '--']
const options = { env, cwd: root, encoding: 'utf8', timeout: 15_000 }
const unprivileged = (program, args, input) => execFileSync('setpriv', [...caps, program, ...args], { ...options, input })
const native = (args, input) => unprivileged(env.SSMT4_HOST_BINARY, args, input)
const mount = (...args) => execFileSync('mount', args, options)
const mountState = path => execFileSync('findmnt', ['-rnT', path, '-o', 'ID,VFS-OPTIONS,FS-OPTIONS'], options).trim().split(/\s+/)
const panel = '#metadata-plan-progress', blocker = 'dataRecovery.reason.gameConfigReadOnly'
const settings = '.titlebar__actions a[href$="/settings"]', recovery = '#settings-menu-maintenance a[href*="section=data-recovery"]'
const dialog = '#metadata-confirmation:modal #metadata-confirm'
const selection = 'tr[data-kind="config-game"][data-key="fixture"][data-source="trusted"] label:has(input[value="restore"])'
// 收藏由 Chromium 单独持久化，作配置卷故障不波及其他存储的对照。
const bookmarkURL = 'https://example.org/ac-015'
let host, page, index, downloadLock

function remount(path, id, mode) {
  // 窗口的 Chromium 档案使用自己的挂载命名空间；在线切换必须作用于同一个 superblock。
  mount('-o', `remount,${path === volume ? '' : 'bind,'}${mode}`, path)
  const [actualId, vfs, fs] = mountState(path)
  const flags = path === volume ? fs : vfs
  assert.equal(actualId, id, `Mount identity changed for ${path}`)
  assert.ok(flags.split(',').includes(mode), flags)
  // 对非特权进程实测 EROFS，挂载标志不能代替真实内核拒绝。
  if (mode === 'ro') {
    unprivileged(process.execPath, ['-e', `require('node:assert/strict').throws(() =>
      require('node:fs').writeFileSync(process.argv[1], '', { flag: 'wx' }), { code: 'EROFS' })`, join(path, 'write-probe')])
  }
  console.log(`[mount] ${path} ID=${actualId} ${flags}${mode === 'ro' ? ' (EROFS)' : ''}`)
}

// 窗口与宿主分别读取进程凭据，不能只假定 setpriv 参数已生效。
function assertCredentials(credentials) {
  const uid = process.getuid()
  assert.match(credentials, new RegExp(`^Uid:\\s+${uid}\\s+${uid}\\s+${uid}\\s+${uid}$`, 'm'))
  for (const capability of ['Prm', 'Eff', 'Amb']) assert.match(credentials, new RegExp(`^Cap${capability}:\\s+0+$`, 'm'))
}

async function openRound(number) {
  const cdp = await connectRound(host, env, number)
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), 'built desktop window')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await until(() => page.run(`Boolean(document.querySelector(${JSON.stringify(settings)}))`), 'ordinary desktop navigation')
  const desktop = await page.run('({ language: document.documentElement.lang, recovery: window.ssmt4Desktop.recovery, databaseReady: window.ssmt4Desktop.databaseReady })')
  assert.deepEqual(desktop, { language: 'en', recovery: false, databaseReady: true }, desktop.recovery
    ? JSON.stringify(await page.run('window.ssmt4Desktop.metadata.status().then(reply => reply?.value?.items?.filter(item => item.state !== "consistent").map(({kind, state, reason}) => ({kind, state, reason})) ?? reply)'))
    : undefined)
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
  const round = (await readFile(join(home, 'rounds'), 'utf8')).trim().split('\n')[number]
  const credentials = await readFile(join(round, 'window-credentials'), 'utf8')
  assertCredentials(credentials)
}

// 原字节、修改时间与 inode 一起比对，避免未授权替换伪装成内容不变。
async function snapshot(path) {
  const { ino, dev, mtimeMs } = await stat(path)
  return { ino, dev, mtimeMs, bytes: await readFile(path) }
}

// 本地化通知必须完整可见并附有诊断号；同一次失败不能再显示成功提示。
async function refused(title) {
  const text = await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback')).find(node =>
    node.checkVisibility() && node.getBoundingClientRect().right <= innerWidth && node.innerText.startsWith(${JSON.stringify(title)}))?.innerText`), `${title} refusal`)
  assert.ok(text.includes(locale['configSave.readOnly']), text)
  assert.match(text, /\[诊断 [0-9a-f-]{36}\]/i)
  assert.equal(await page.run(`Array.from(document.querySelectorAll('.el-message--success.app-feedback,.el-notification:has(.el-notification--success)')).some(node => node.checkVisibility())`), false)
  console.log(`[save] ${text.replace(/\s+/g, ' ')}`)
}

async function saveWhileReadOnly() {
  // 原日志策略与令牌同时保留；两个表单仍须保持重试能力。
  const files = [log, token], before = await Promise.all(files.map(snapshot)), entries = (await readdir(config)).sort()
  await page.click(settings)
  await page.click('#settings-menu-maintenance a[href*="log-config"]')
  await until(() => page.run('document.querySelector("#log-storage-enabled")?.checked'), 'original log policy')
  await page.click('#log-storage-enabled')
  await page.click('#log-storage-save')
  await refused(locale['settings.logs.storage'])
  assert.deepEqual(await page.run('({ checked: document.querySelector("#log-storage-enabled").checked, retry: !!document.querySelector("#log-storage-save:enabled") })'), { checked: false, retry: true })

  await page.click('#settings-menu-general a[href*="section=general"]')
  const form = 'form:has(#github-token)', submit = `${form} button[type=submit]`, status = `${form} [role=status]`
  const configured = locale['settings.github.tokenConfigured'], draft = 'fixture_unsaved_43'
  await until(() => page.run(`document.querySelector(${JSON.stringify(status)})?.innerText === ${JSON.stringify(configured)}`), 'original token status')
  await page.replaceInput('#github-token', draft)
  await page.click(submit)
  await refused(locale['settings.github.token'])
  const tokenStatus = JSON.stringify(status), retryButton = JSON.stringify(`${submit}:enabled`)
  const tokenDraft = await page.run(`({ draft: document.querySelector('#github-token').value, configured: document.querySelector(${tokenStatus}).innerText,
    retry: !!document.querySelector(${retryButton}) })`)
  assert.deepEqual(tokenDraft, { draft, configured, retry: true })
  assert.deepEqual(await Promise.all(files.map(snapshot)), before)
  const after = await readdir(config)
  assert.deepEqual(after.sort(), entries)
  console.log('[save] Both drafts stayed editable; original policy and token bytes, inodes, and directory entries are unchanged.')
}

async function bookmark(create = false) {
  await page.click('a[href$="/websites"]')
  if (create) {
    await page.click('.directory-tools button')
    await page.replaceInput('dialog[open] input[autofocus]', 'AC-015 independent bookmark')
    await page.replaceInput('dialog[open] input[type=url]', bookmarkURL)
    await page.click('dialog[open] button[type=submit]')
  }
  await until(() => page.run(`Array.from(document.querySelectorAll('section[aria-labelledby=personal-heading] li a')).some(node => node.href === ${JSON.stringify(bookmarkURL)} && node.checkVisibility())`), 'independent Chromium bookmark')
}

async function enterRecovery() {
  await page.click(settings)
  await page.click(recovery)
}

const confirm = async selector => { await page.click(selector); await page.click(dialog) }
const progress = () => JSON.parse(native(['ui-metadata', 'status'])).planProgress
const steps = () => index.prepare('SELECT id, kind, key, action, done FROM steps ORDER BY ordinal').all()
const head = () => index.prepare("SELECT current, generation FROM heads WHERE kind='config-game' AND key='fixture'").get()

// 同时核对可见阶段、允许动作以及独立原生回执，不能由任一方推导另一方。
async function checkPhase(stage, phase, reason) {
  const view = await until(() => page.run(`(() => {
    const node = document.querySelector('${panel}[data-phase="${phase}"]')
    if (!node?.checkVisibility() || !document.querySelector('#metadata-check:enabled')) return
    return { text: node.innerText, cancel: !!document.querySelector('#metadata-cancel:enabled')?.checkVisibility(),
      restart: !!document.querySelector('#metadata-restart:enabled')?.checkVisibility() }
  })()`), `visible ${phase} plan after browser observation/check`)
  assert.ok(view.text.includes(locale[`dataRecovery.planProgress.phase.${phase}`]), view.text)
  assert.ok(view.text.includes(locale[`dataRecovery.planProgress.${phase === 'settled' ? 'verified' : 'unverified'}`]), view.text)
  assert.equal(view.text.includes(locale[blocker]), !!reason, view.text)
  assert.equal(view.cancel, phase === 'queued', view.text)
  assert.equal(view.restart, phase === 'queued', view.text)
  const actual = progress()
  assert.equal(actual.phase, phase)
  assert.equal(actual.blocker, reason)
  assert.deepEqual(actual.items, [{ kind: 'config-game', key: 'fixture', verified: phase === 'settled' }])
  console.log(`[plan/${stage}] ${view.text.replace(/\s+/g, ' ')} (cancel=${view.cancel}, restart=${view.restart})`)
}

try {
  // 故障卷位于私有 HOME 内；业务配置和系统 SQLite 不挂到调用者的目录。
  await mkdir(env.XDG_RUNTIME_DIR, { mode: 0o700 })
  await mkdir(volume, { mode: 0o700 })
  mount('-t', 'tmpfs', '-o', `size=8m,mode=0700,uid=${process.getuid()},gid=${process.getgid()}`, 'tmpfs', volume)
  await mkdir(config, { mode: 0o700 })
  const [configId] = mountState(config)
  native(['ui-storage', 'set', 'config', config])
  assert.equal(JSON.parse(native(['storage-bootstrap'])).active.config, config)
  native(['ui-preferences', 'language', 'en'])
  native(['ui-preferences', 'checkUpdatesOnStart', 'false'])
  native(['ui-preferences', 'github-token', 'save'], 'fixture_original_42')
  await writeFile(log, JSON.stringify({ enabled: true, maxFileMiB: 20, maxFileAgeSeconds: 0, maxSessionMiB: 0,
    maxFiles: 10, maxTotalMiB: 512, maxDays: 0, compress: true }), { mode: 0o600 })
  await mkdir(games, { recursive: true, mode: 0o700 })
  // 子目录单独绑定，使第二阶段可以只限制 games 而不限制整个配置卷。
  mount('--bind', games, games)
  const [gamesId] = mountState(games)
  assert.notEqual(gamesId, configId)
  const trusted = 'version=2\ngame_id=fixture\nquality=trusted\n', live = trusted.replace('=trusted', '=outside')
  await writeFile(game, trusted)

  // 正常窗口可在下载服务被占用时启动；下载连接若长期打开配置卷上的 SQLite，则内核拒绝在线只读重挂载。
  const lock = join(home, '.SSMT4-Linux/download.lock')
  await writeFile(lock, '', { flag: 'a', mode: 0o600 })
  downloadLock = spawn('flock', ['--exclusive', lock, 'sh', '-c', 'echo locked; exec cat >/dev/null'], { env, stdio: ['pipe', 'pipe', 'inherit'] })
  const [locked] = await once(downloadLock.stdout, 'data', { signal: AbortSignal.timeout(5_000) })
  assert.equal(locked.toString().trim(), 'locked')
  env.SSMT4_ELECTRON = await installProbeRuntime(env)
  // 监督者和真实窗口分开确认能力清零，否则 root 命名空间可能掩盖拒绝。
  host = spawn('setpriv', [...caps, env.SSMT4_HOST_BINARY, 'desktop'], { env, cwd: root, stdio: ['ignore', 'ignore', 'inherit'] })
  await openRound(0)
  assertCredentials(await readFile(`/proc/${host.pid}/status`, 'utf8'))
  index = new DatabaseSync(indexPath, { readOnly: true, timeout: 2_000 })
  const observed = index.prepare(`SELECT 1 FROM state WHERE name GLOB 'browser-observation-*' AND json_extract(value, '$.closed') = 0
    AND json_extract(value, '$.session') = (SELECT json_extract(value, '$') FROM state WHERE name = 'sessionId')`)
  await until(() => observed.get(), 'browser observation of the first normal window')
  await bookmark(true)
  // 第一阶段让两种普通设置共享只读卷，恢复可写后再准备真实待办。
  remount(volume, configId, 'ro')
  await saveWhileReadOnly()
  remount(volume, configId, 'rw')
  // 释放下载锁后保持其正常退出，后续不借助该锁阻止计划发布。
  const unlocked = once(downloadLock, 'exit')
  downloadLock.stdin.end()
  assert.deepEqual(await unlocked, [0, null])

  const originalHead = head()
  assert.ok(originalHead, 'The first normal window must have recorded the trusted configuration')
  await writeFile(game, live)
  const original = await snapshot(game)
  // 用活动文件与可信头的真实差异生成还原候选，不直接注入待办。
  await enterRecovery()
  await page.click('#metadata-check')
  await until(() => page.run(`Boolean(document.querySelector(${JSON.stringify(selection)})?.querySelector('input:enabled'))`), 'selectable trusted restore')
  if (!(await page.run(`document.querySelector(${JSON.stringify(selection)}).checkVisibility()`))) await page.click('#metadata-toggle-groups')
  await page.click(selection)
  await confirm('#metadata-plan')
  await checkPhase('before-restart', 'queued')
  const queued = steps()
  assert.equal(queued.length, 1)
  const gameEntries = (await readdir(games)).sort()

  // 单游戏目录仍只读时监督重启；父卷写入和其他功能应继续工作。
  remount(games, gamesId, 'ro')
  assert.ok(mountState(config).slice(1).every(flags => flags.split(',').includes('rw')), 'Only config/games is read-only for the recovery stage')
  await confirm('#metadata-restart')
  await openRound(1)
  await enterRecovery()
  // Check is enabled only after Chromium's start attestation returns. Also require this session's actual observation.
  await until(() => observed.get(), 'browser observation of the restarted window')
  await checkPhase('read-only-startup', 'queued', blocker)
  // 手工复查只能刷新报告，不能消耗待办、保全原件或推进可信头。
  await page.click('#metadata-check')
  await checkPhase('read-only-recheck', 'queued', blocker)
  assert.deepEqual(await snapshot(game), original)
  assert.deepEqual((await readdir(games)).sort(), gameEntries)
  assert.deepEqual(head(), originalHead)
  assert.deepEqual(steps(), queued, 'The same untouched plan must remain queued')
  await bookmark()
  console.log('[plan] Chromium bookmark, original game file, trusted head and queued plan survived EROFS.')

  // 同一个挂载恢复可写后沿用原计划，不能生成另一个替代授权。
  remount(games, gamesId, 'rw')
  await enterRecovery()
  await confirm('#metadata-restart')
  await openRound(2)
  await enterRecovery()
  await checkPhase('writable-retry', 'settled')
  assert.deepEqual(steps(), [])
  const restored = configFields(await readFile(game, 'utf8'))
  assert.deepEqual(restored, { game_id: 'fixture', quality: 'trusted' })
  assert.deepEqual(head(), originalHead)
  // 发布后的成功除回读外还要找到唯一保全文件及独立收藏。
  const archives = (await readdir(games)).filter(name => name.startsWith('.ssmt4-recovery-'))
  assert.equal(archives.length, 1)
  assert.equal(await readFile(join(games, archives[0], 'fixture.conf'), 'utf8'), live)
  await bookmark()
  // 保留产品窗口的最后可见内容，同时让原断言作为失败退出。
} catch (error) {
  if (page) console.error('Last window:', await page.run('document.body.innerText.slice(0, 3500)').catch(cause => cause.message))
  throw error
} finally {
  index?.close()
  await stopProcess(host)
  await stopProcess(downloadLock)
}
