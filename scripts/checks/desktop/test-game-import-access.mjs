// AC-002/012/013：临时外部目录和固定组件均走真实桌面宿主；不借用用户 systemd 会话。
import assert from 'node:assert/strict'
import { lstat, mkdir, mkdtemp, readFile, readlink, realpath, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { pageDriver, until } from './desktop-probe-cdp.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from './desktop-probe-display.mjs'
import { probeWindow } from './desktop-probe-window.mjs'
import { assertTextFile, requirePackagedPage } from './desktop-probe-files.mjs'
import { channel, cli, components, contents, denied, entry, fixture, gameId, hostRequest, identity,
  prefixTree, relocated, repo, storedBinding, versionId } from './game-import-fixture.mjs'

const messages = JSON.parse(await readFile(join(repo, 'locales/en.json'), 'utf8'))
const dialog = 'dialog.game-editor[open]', install = `${dialog} .install-page`, toolbar = `${install} .install-toolbar`
const dock = '.launch-bar__actions button.launch-bar__download', dockInstall = `${dock}[aria-haspopup="dialog"]`
const play = `${dock}:not([aria-haspopup])`
const refresh = `${toolbar} > button:first-of-type`, previewTitle = '#launch-command-preview-title'
// 只使用真实 Dock 操作、自动路径和预览，不直接调用渲染器 IPC。
const bindingCard = `${install} .install-card:has(.body-details)`
const notices = '.el-notification.app-feedback'
const unavailableScope = '无法建立游戏会话：需要可用的 systemd 用户服务和 cgroup v2。'

// 文案使用真实发布翻译，防止脚本与页面各自保存一份期望值。
function text(key) {
  assert.ok(messages[key], `缺少窗口验收文案：${key}`)
  return messages[key]
}

// 可见性而非 DOM 存在决定用户能否看到路径或操作。
function visible(page, selector, projection = 'node.innerText.trim()') {
  return page.run(`[...document.querySelectorAll(${JSON.stringify(selector)})]
    .filter(node => node.checkVisibility({visibilityProperty:true}))
    .map(node => ${projection})`)
}

function controls(page, selector) {
  return visible(page, selector, '({ text: node.innerText.trim(), enabled: !node.matches(":disabled,[aria-disabled=true]") })')
}

async function observeInstall(page, binding, state) {
  const ready = state === 'ready', badge = text(`game.import.${state}`)
  await page.click(dockInstall)
  // 安装面板挂载会读取一次；再触发实际刷新，让断盘和权限变化走用户的重试入口。
  await page.click(refresh)
  const dockActions = await until(async () => {
    if (!(await visible(page, `${toolbar} .badge`)).includes(badge) || !(await controls(page, refresh))[0]?.enabled) return
    const buttons = await controls(page, dock)
    const play = buttons.some(row => row.enabled && row.text === text('game.launch.start'))
    return play === ready && buttons.some(row => row.enabled && row.text === badge) && buttons
  }, `安装状态和 Dock 操作 ${badge}`)
  // 同一次刷新要同时验证本体面板和 Dock，不能只看状态徽标。
  const actions = await controls(page, `${install} button`)
  const details = await visible(page, `${bindingCard} .body-details dd bdi`)
  const paths = await visible(page, `${install} .path-list dd bdi`)
  const guidance = await visible(page, `${install} p`)
  const enabled = key => actions.find(row => row.text === text(key))?.enabled
  const detailText = JSON.stringify(details)
  assert.ok(details.includes(binding.root) && details.includes(binding.entry), detailText)
  // 登记的映射与 Prefix 不随可用性改变，故障期间仍呈现原路径。
  assert.deepEqual(paths.slice(0, 2), [binding.gameDir, binding.prefix])
  assert.equal(enabled('game.install.refreshStatus'), true)
  assert.equal(enabled('game.import.forget'), true)
  assert.equal(enabled('game.import.chooseFolder'), undefined)
  assert.equal(enabled('game.import.correctEntry'), ready || state === 'missingEntry' ? true : undefined)
  // 权限未知时不得提供会改写登记的更新检查入口。
  if (state === 'accessDenied') assert.equal(enabled('game.update.check'), undefined)
  const hint = ready ? undefined : text(`game.import.${state}Hint`)
  if (hint) {
    const guidanceText = JSON.stringify(guidance)
    assert.ok(guidance.includes(hint), guidanceText)
  }
  return { badge, hint, dockActions, actions, details, paths }
}

// 拒绝的预览不应暴露旧命令或继续沿用上一次计算的入口。
async function observePreview(page, executable, state) {
  const ready = state === 'ready', title = text('game.launch.commandPreview')
  await page.click(`${dialog} .editor-rail nav button:nth-child(2)`)
  await page.click(`${dialog} .launch-page > details.editor-section:has(${previewTitle}) > summary`)
  const panel = `${dialog} details:has(> summary ${previewTitle})`
  await page.click(`${panel} > summary`)
  assert.deepEqual(await visible(page, previewTitle), [title])
  const output = '#launch-command-preview'
  let command, hint
  if (ready) {
    // 加载占位不是命令；预览必须由实际宿主解析到本体内的真实入口。
    command = await until(async () => {
      const [resolved] = await visible(page, output)
      return resolved?.includes(executable) && resolved
    }, '包含实测入口的启动命令')
  } else {
    // 不可用时同时核对定向建议和空命令，避免显示上轮缓存。
    const help = await until(async () => (await visible(page, `${panel} [role="status"]`))[0], `预览受阻说明 ${state}`)
    hint = text(`game.import.${state}Hint`)
    assert.equal(help, hint)
    assert.deepEqual(await visible(page, output), [])
  }
  const fields = `${dialog} .launch-page .path-controls input`
  const expected = ready ? [executable, dirname(executable)] : ['', '']
  const automatic = await until(async () => {
    const values = (await visible(page, fields, 'node.value')).slice(0, 2)
    return values.length === expected.length && values.every((value, i) => value === expected[i]) && values
  }, `自动启动路径 ${state}`)
  return { title, command, hint, automatic }
}

async function observe(page, { binding, executable }, { name, state }) {
  const installation = await observeInstall(page, binding, state)
  const preview = await observePreview(page, executable, state)
  const observation = JSON.stringify({ installation, preview })
  console.log(name, observation)
  await closeEditor(page)
  return preview.command
}

async function closeEditor(page) {
  await page.click(`${dialog} .editor-heading form button`)
  await until(() => page.run('!document.querySelector("dialog.game-editor")'), '设置窗口关闭')
}

function waitPlay(page) {
  return until(async () => (await controls(page, play)).some(row => row.enabled && row.text === text('game.launch.start')), '可点击的游戏启动')
}

async function refuseLaunch(page, gameName, reason) {
  const cards = () => visible(page, notices,
    '({ title: node.querySelector(".el-notification__title")?.innerText.trim(), body: node.querySelector(".el-notification__content")?.innerText.trim() })')
  // 要求一条本次产生的新通知，同一窗口还可能显示前一次失败。
  const matches = body => typeof reason === 'string' ? body.includes(reason) : reason.test(body)
  const before = await cards()
  await waitPlay(page)
  await page.click(play)
  await until(async () => (await cards()).find(row => row.title === gameName && row.body && matches(row.body) &&
    !before.some(prior => prior.title === row.title && prior.body === row.body)), `实际启动被拒：${reason}`)
  await waitPlay(page)
}

// 固定版本不可用时仍保留选择，不能切换到另一条可运行的登记项。
async function observePins(page, pins, missing) {
  await page.click(dockInstall)
  await page.click(`${dialog} .editor-rail nav button:nth-child(3)`)
  const section = `${dialog} details.editor-section:has(> .collapse-content select option[value="local:${pins.proton.id}"])`
  await page.click(`${section} > summary`)
  for (const [kind, row] of Object.entries(pins)) {
    // 必须同时存在固定项和可用备选，才足以排除静默回退。
    const id = `local:${row.id}`
    const select = `${section} select:has(option[value="${id}"])`
    const alternative = `local:${versionId(kind, 'alternate')}`
    const choice = await until(async () => {
      const [found] = await visible(page, select,
        `({ value: node.value, options: [...node.options].map(({ value, text, disabled }) => ({ value, text, disabled })) })`)
      return found?.options.some(option => option.value === alternative && !option.disabled) && found
    }, `${kind} 固定版本及可用替代版本`)
    assert.equal(choice.value, id)
    const selected = choice.options.find(option => option.value === id)
    assert.equal(selected?.disabled, missing === kind)
    if (missing === kind) assert.equal(selected.text, text('game.runtime.missingVersion').replace('{mode}', id))
    assert.deepEqual(await visible(page, `${section} a[href*="section=${kind}"]`), [text(`game.runtime.${kind}Manager`)])
  }
  await closeEditor(page)
}

async function exerciseWindow(page, socket, { game, home }) {
  const { parent, root, executable, profile, gameName, pins, component, database } = game
  // 经真实宿主绑定，不能注入 SQLite 记录来跳过路径和权限检查。
  const { ok } = await hostRequest(socket, 'bindGameDirectory', { gameId, root, channel, entry: '' })
  assert.equal(ok, true)
  const status = () => hostRequest(socket, 'gameStatus', { gameId })
  // 外部登记必须与托管安装互斥，不能顺便写入安装记录。
  const { imported: binding, installed } = await status()
  assert.equal(installed, null)
  assert.equal(binding.associated, false)
  assert.deepEqual([binding.state, binding.root, binding.channel, binding.entry], ['ready', root, channel, entry])
  assert.equal(await readlink(binding.gameDir), root)
  assert.ok((await lstat(binding.prefix)).isDirectory())
  const save = join(binding.prefix, 'drive_c/users/player/save.dat')
  // 实测变更期间保护真实前缀中的二进制存档和文本注册表。
  try {
    await mkdir(dirname(save), { recursive: true, mode: 0o700 })
    await writeFile(save, Buffer.from([0x03, 0, 0xff]), { mode: 0o600, flag: 'wx' })
    await writeFile(join(binding.prefix, 'user.reg'), 'preserve registry\n', { mode: 0o600, flag: 'wx' })
  } catch (cause) {
    throw new Error('无法布置用于保全检查的临时 Prefix 原件', { cause })
  }
  const snapshot = async () => [storedBinding(database), await prefixTree(binding.prefix)]
  const before = await snapshot()
  const storedProfile = JSON.parse(Buffer.from(before[0][1]).toString('utf8'))
  assert.deepEqual(storedProfile, profile)
  // 每次拒绝均要保留原绑定和前缀；启动哨兵必须始终不存在。
  const unchanged = async () => {
    assert.deepEqual(await snapshot(), before)
    assert.equal(await readlink(binding.gameDir), root)
    const started = stat(join(home, 'proton-ran'))
    await assert.rejects(started, { code: 'ENOENT' })
  }
  const original = await Promise.all([root, executable, binding.gameDir, binding.prefix].map(identity))
  const target = { binding, executable }
  const stage = (name, state) => observe(page, target, { name, state })
  const verifyPinnedCommand = command => {
    for (const path of [executable, join(pins.proton.path, 'proton'), pins.dxvk.path]) assert.ok(command.includes(path), command)
  }
  // 健康对照必须实际解析已绑定的 EXE 与两种固定组件。
  verifyPinnedCommand(await stage('healthy', 'ready'))
  await waitPlay(page)
  await relocated(root, async () => {
    const missingRoot = stat(root)
    await assert.rejects(missingRoot, { code: 'ENOENT' })
    // Dock 尚未刷新时，真实点击也必须由宿主拒绝，不能只依赖预览隐藏按钮。
    await refuseLaunch(page, gameName, text('game.import.offlineHint'))
    await unchanged()
    await stage('root-renamed', 'offline')
  })
  // 原目录回来后同一窗口即可重新解析；无用户 systemd 仍阻止运行游戏。
  verifyPinnedCommand(await stage('root-restored-in-same-window', 'ready'))
  await refuseLaunch(page, gameName, unavailableScope)
  await unchanged()
  await relocated(executable, async () => {
    const missingExecutable = readFile(executable)
    await assert.rejects(missingExecutable, { code: 'ENOENT' })
    await stage('entry-renamed', 'missingEntry')
  })
  await denied(executable, executable, () => stage('entry-denied', 'accessDenied'))
  // 插入已恢复状态，确保两个同名拒绝阶段不会通过复用旧的窗口快照。
  await stage('entry-restored', 'ready')
  // 用入口、原根、上级目录三个故障区分不同层的访问检查。
  await denied(root, executable, () => stage('root-denied', 'accessDenied'))
  await stage('root-restored', 'ready')
  await denied(parent, executable, () => stage('ancestor-denied', 'accessDenied'))
  await stage('restored', 'ready')
  // 归位不是重新绑定；数据库关系及磁盘文件身份必须原样恢复。
  assert.deepEqual((await status()).imported, binding)
  assert.deepEqual(await Promise.all([root, executable, binding.gameDir, binding.prefix].map(identity)), original)
  // Proton 和 DXVK 每次只移走当前固定项，另一个可选版本仍可用。
  for (const [kind, row] of Object.entries(pins)) {
    const originalComponent = await identity(row.path)
    await relocated(row.path, async () => {
      assert.deepEqual(component(kind), { ...row, missing: true })
      assert.equal(component(kind, 'alternate').missing, false)
      // 真正点启动也必须拒绝，不能自动借用已安装的替代版本。
      const direction = new RegExp(`(?=.*${components[kind]})(?=.*(?:安装|install))(?=.*(?:选择|select|choose))`, 'i')
      await refuseLaunch(page, gameName, direction)
      await unchanged()
      await observePins(page, pins, kind)
      await unchanged()
    })
    // 原组件归位后无需重存配置；同一版本仍可被选中和解析。
    assert.deepEqual(component(kind), row)
    assert.deepEqual(await identity(row.path), originalComponent)
  }
  await observePins(page, pins)
  // 组件归位后仍需通过真实预检，再在隔离的服务边界停止。
  verifyPinnedCommand(await stage('components-restored', 'ready'))
  await refuseLaunch(page, gameName, unavailableScope)
  await unchanged()
  assert.deepEqual(cli(env, ['ui-game-profile', 'read', gameId]), profile)
  await assertTextFile(executable, contents)
}

assert.notEqual(process.getuid(), 0, '应用必须以非 root 用户运行，才能观察到权限拒绝')
await requirePackagedPage(repo)
const home = await realpath(await mkdtemp(join(tmpdir(), 'ssmt4-import-window-')))
const env = { ...probeEnvironment(home, repo), SSMT4_RUNTIME_NODE: process.execPath, TMPDIR: home }
// 此专项刻意不给宿主桌面用户总线，以便健康路径也在游戏执行前停止。
delete env.SYSTEMD_BUS_ADDRESS
let display, electron
try {
  if (process.argv[2] === '--gamescope-display') {
    // 只由同目录的 headless 包装器调用；该 DISPLAY 来自隔离命名空间中的 gamescope。
    assert.match(process.env.DISPLAY ?? '', /^:\d+$/)
    env.DISPLAY = process.env.DISPLAY
    await mkdir(env.XDG_RUNTIME_DIR, { mode: 0o700 })
  } else {
    display = await displayServer(env)
    env.DISPLAY = await privateDisplay(display)
  }
  const game = await fixture(env)
  const { child, cdp } = await probeWindow(repo, env)
  electron = child
  // 只附着打包的真实窗口，不与调试端口或开发桌面共享状态。
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '实际 Electron 静态窗口')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  const page = pageDriver(cdp, sessionId)
  await page.command('Page.bringToFront', {})
  await until(async () => (await controls(page, dockInstall))[0]?.enabled, '实际游戏 Dock')
  // 按当前窗口的启动记录找到宿主；不重用其他窗口或应用的套接字。
  const round = (await readFile(join(home, 'rounds'), 'utf8')).trim().split('\n')[0]
  const socket = (await readFile(join(round, 'download-socket'), 'utf8')).trim()
  assert.ok(socket, '测试必须连接当前真实桌面宿主的下载套接字')
  // 失败时记录窗口可见证据，原异常仍须导致非零退出。
  await exerciseWindow(page, socket, { game, home }).catch(async cause => {
    console.error('失败时窗口可见内容：', await page.run('document.body.innerText.slice(0, 4000)').catch(error => error.message))
    throw cause
  })
  console.log('AC-012：拒绝访问、离线和缺少入口在真实窗口中分别显示；原绑定、映射、前缀和 EXE 未变。')
  console.log('AC-002/013：同窗实点启动拒绝离线原根和缺少的固定 Proton/DXVK；登记、配置字节和 Prefix 未变。归位后越过预检，在隔离的 systemd 会话边界停止。不代表已运行游戏或实测物理拔盘。')
} finally {
  await stopProcess(electron)
  await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
