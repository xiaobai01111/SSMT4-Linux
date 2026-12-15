// 真实窗体送出设置；只让临时 HOME 的指定文件在发布后收到目录同步错误。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { capture, pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { probeWindow } from '../common/desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const home = await mkdtemp(join(tmpdir(), 'ssmt4-config-publication-'))
const env = probeEnvironment(home, root)
const logs = process.argv[2] === '--logs'
const config = join(home, '.SSMT4-Linux', 'config')
const file = join(config, logs ? 'log-storage.json' : 'github.token')
const token = 'fixture_only_42'
const helper = args => execFileSync(env.SSMT4_HOST_BINARY, args, { env, cwd: root, encoding: 'utf8' })
let display, electron

async function openDesktop() {
  // 在注入故障前验证目标正是隔离的活动配置，不依赖默认路径猜测。
  helper(['storage-bootstrap'])
  const storage = JSON.parse(helper(['ui-storage']))
  assert.equal(storage.active.config, config)
  helper(['ui-preferences', 'language', 'en'])
  const shim = join(home, 'config-fault.so')
  execFileSync('cc', ['-shared', '-fPIC', '-O2', '-o', shim, 'src-rust/tests/fixtures/support/config_fault.c'], { cwd: root })
  display = await displayServer(env)
  env.DISPLAY = await privateDisplay(display)
  // 只模拟重命名后的目录同步失败，不能替换或截断发布前的文件。
  const { child, cdp } = await probeWindow(root, { ...env, LD_PRELOAD: shim, SSMT4_TEST_CONFIG_FAULT_HELPER: env.SSMT4_HOST_BINARY,
    SSMT4_TEST_CONFIG_FAULT_TARGET: file, SSMT4_TEST_CONFIG_FAULT_PHASE: 'after' })
  electron = child
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '真实设置窗口')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  const page = pageDriver(cdp, sessionId)
  // 窗口获得焦点后使用 CDP 输入，实际触发产品 IPC。
  await page.command('Page.bringToFront', {})
  const settings = '.titlebar__actions a[href$="/settings"]'
  await until(() => page.run(`Boolean(document.querySelector(${JSON.stringify(settings)}))`), '设置入口')
  if (await page.run('window.ssmt4Desktop.resourceMissing')) await page.click('dialog[open][aria-labelledby="resource-loss-title"] form button')
  await page.click(settings)
  return page
}

async function submit(page) {
  // 日志开关和令牌分别经过各自的保存表单，不共用写入路径。
  if (logs) {
    await page.click('#settings-menu-maintenance a[href*="log-config"]')
    await until(() => page.run('document.querySelector("#log-storage-enabled")?.checked'), '写盘的初始设置')
    await page.click('#log-storage-enabled')
    await page.click('#log-storage-save')
  } else {
    await page.click('#settings-menu-general a[href*="section=general"]')
    await until(() => page.run('document.querySelector("form:has(#github-token) [role=status]")?.innerText.includes("anonymous")'), '未配置令牌的初始状态')
    await page.replaceInput('#github-token', token)
    await page.click('form:has(#github-token) button[type="submit"]')
  }
}

try {
  const page = await openDesktop()
  await submit(page)
  // 提示必须完整可见，并可通过原生诊断号关联日志。
  await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback')).some(node =>
    node.checkVisibility() && node.getBoundingClientRect().right <= innerWidth && node.innerText.includes('if the system loses power')
      && /\\[诊断 [0-9a-f-]{36}\\]/i.test(node.innerText))`), '完整可见的发布后持久化警告及本次诊断号')
  // 目录同步失败不回滚已经写出的字节；页面也应呈现已发布状态。
  const actual = await readFile(file, 'utf8')
  if (logs) {
    assert.equal(JSON.parse(actual).enabled, false)
    assert.equal(await page.run('document.querySelector("#log-storage-enabled").checked'), false)
    assert.equal(await page.run('Boolean(document.querySelector(".el-message--success.app-feedback"))'), false)
  } else {
    assert.equal(actual, token)
    assert.equal(await page.run('document.querySelector("#github-token").value'), '')
    assert.equal(await page.run('document.querySelector("form:has(#github-token) [role=status]").innerText'), 'Token configured')
  }
  // 截图必须在原生回读和页面去重断言通过之后采集。
  await capture(page, process.argv[logs ? 3 : 2])
  console.log(`真实 Electron：${logs ? '日志策略' : 'GitHub 令牌'}已写入；界面显示当前状态并报告持久化警告。`)
} finally {
  await stopProcess(electron)
  await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
