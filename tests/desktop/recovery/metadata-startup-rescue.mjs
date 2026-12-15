import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdir, readFile, readlink, readdir, rename, stat, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { until } from '../common/desktop-probe-cdp.mjs'
import { stopProcess } from '../common/desktop-probe-display.mjs'
import { assertTextFile } from '../common/desktop-probe-files.mjs'

// 信号发给真实宿主，并在同一次监听中核对退出，不猜测进程何时结束。
const ended = child => once(child, 'exit', { signal: AbortSignal.timeout(15_000) })

async function holdStartup(directory) {
  // 在真正的 Session 启动锁处等待：此时尚未打开恢复库、应用待办或派生 Chromium。
  const child = spawn('flock', ['-xn', directory, 'sh', '-c', 'echo locked; cat >/dev/null'], { stdio: ['pipe', 'pipe', 'inherit'] })
  const exit = once(child, 'exit')
  try {
    const ready = once(child.stdout, 'data', { signal: AbortSignal.timeout(5_000) })
    await Promise.race([ready, exit.then(() => { throw new Error('无法取得隔离布局启动锁') })])
    return async () => { child.stdin.end(); assert.deepEqual(await exit, [0, null]) }
  } catch (error) {
    await stopProcess(child)
    throw error
  }
}

// 不存在的持久文件也记入快照，以检出只读窗口意外创建日志。
async function fingerprint(path) {
  try {
    const { ino, mtimeMs, size } = await stat(path)
    return { ino, mtimeMs, size, bytes: await readFile(path) }
  } catch (error) {
    if (error.code === 'ENOENT') return null
    throw error
  }
}

async function openRescue(page, home, failures) {
  const title = await until(() => page.run(`document.querySelector('#rescue-title')?.checkVisibility()
    && document.querySelector('#rescue-title').textContent`), '可见的独立只读救援窗口')
  // 只读页独立于主应用，无业务或通用 Electron 桥。
  assert.match(title, /只读启动救援|Read-only startup rescue/)
  assert.equal(await page.run('typeof window.ssmt4Desktop'), 'undefined', '救援不能安装业务桥')
  assert.equal(await page.run('typeof window.ssmt4Rescue'), 'undefined', '救援回执仅限预加载的隔离世界')
  assert.equal(await page.run('typeof window.require'), 'undefined')
  assert.match(await page.run('location.pathname'), /\/src\/windows\/startupRescue\/index\.html$/)
  await page.click('details summary')
  const text = await page.run(`document.querySelector('#rescue-diagnostic').checkVisibility()
    && document.querySelector('#rescue-diagnostic').textContent`)
  assert.equal(typeof text, 'string')
  const report = JSON.parse(text)
  // 用户可见的计数与无法读取分别报告，不能显示私人路径和书签。
  assert.equal(report.mode, 'read-only')
  assert.equal(report.consecutiveFailures, failures)
  assert.equal(report.status, failures === null ? 'startup-record-unavailable' : 'repeated-startup-failure')
  const displayed = await page.run('document.body.innerText')
  for (const data of [home, 'Recovery fixture', 'https://example.org/recovery']) assert.ok(!displayed.includes(data))
}

async function clickRetry(page) {
  await page.click('#rescue-retry')
  assert.equal(await page.run('document.querySelector("#rescue-confirmation").matches(":modal")'), true)
}

async function confirmRetry(page) {
  try {
    await page.click('#rescue-confirm')
  } catch (error) {
    // 真正的重试会立即退出救援窗口；只有随后观察到新启动才算确认成功。
    if (error.message !== 'CDP 回执管道已关闭') throw error
  }
}

async function endHost(child, signal, expected) {
  const exit = ended(child)
  assert.ok(child.kill(signal))
  assert.deepEqual(await exit, expected)
}

async function proveUnavailableRecord({ home, guard, launch, pageAt, snapshot }, clean) {
  // 不受信任的启动账本路径使用隔离链接，不能读写链接后的账本。
  const target = join(home, 'startup-not-authorized')
  const sentinel = join(target, 'launches.json')
  try {
    await mkdir(target, { mode: 0o700 })
    await writeFile(sentinel, 'unchanged')
    await rename(guard, `${guard}.saved`)
    await symlink(target, guard)
  } catch (cause) {
    throw new Error('无法构造不受信任的临时启动记录路径', { cause })
  }
  const deniedHost = launch()
  const denied = await pageAt(6)
  await openRescue(denied, home, null)
  await clickRetry(denied)
  await confirmRetry(denied)
  // 重试仍进入读不到记录的窗口，不清理链接目标或业务数据。
  const deniedAgain = await pageAt(7)
  await openRescue(deniedAgain, home, null)
  await endHost(deniedHost, 'SIGTERM', [0, null])
  assert.equal(await readlink(guard), target)
  const actual = await readdir(target)
  assert.deepEqual(actual, ['launches.json'])
  await assertTextFile(sentinel, 'unchanged')
  assert.deepEqual(await snapshot(), clean, '启动记录无授权时业务数据不变')
}

async function rememberRescueBaseline({ launch, pageAt, enterNormal, bookmark, quit, preparePortableRescueFixture, snapshot }, paths) {
  // 正常窗口保存真实业务数据，再连续中断，避免空库产生假阳性。
  launch()
  const first = await pageAt(0)
  await enterNormal(first)
  await bookmark(first, true)
  await quit(first)
  // 救援里的设置核验使用独立的包，不借助发生故障的活动库。
  const backup = await preparePortableRescueFixture(paths)
  return { backup, before: await snapshot() }
}

// 并发宿主仍属于本轮临时 HOME；重试与其他在途启动不共用计数。
export async function proveStartupRescue({ home, root, env, config, db, start, pageAt, enterNormal, quit, bookmark, capture, previewImage }) {
  const { preparePortableRescueFixture, provePortableReadOnly } = await import('./metadata-portable-settings.mjs')
  const data = join(home, '.SSMT4-Linux')
  const guard = join(home, '.ssmt4-desktop-startup')
  const recoveryDb = join(data, 'Metadata', 'index.sqlite3')
  const assets = join(data, 'resource')
  // 主库、恢复库及事务伴随文件共同比对，不从窗口是否可见推断只读。
  const observations = [db, recoveryDb].flatMap(path => [path, `${path}-wal`, `${path}-journal`])
  observations.push(join(config, 'global.conf'), join(root, 'resource/resource/sources.toml'))
  const assetEntries = () => readdir(assets).then(entries => entries.sort(), error => {
    if (error.code === 'ENOENT') return null
    throw error
  })
  const snapshot = async () => ({ files: await Promise.all(observations.map(fingerprint)), assets: await assetEntries() })
  // 已退出的宿主从清理集合中移除，仍存活的必须回收。
  const children = new Set()
  let release
  const launch = () => {
    const child = start()
    children.add(child)
    child.once('exit', () => children.delete(child))
    return child
  }
  const waitForAttempts = (count, failures) => until(async () => {
    // 账本仅供探针选择强杀时刻；用户可见阈值由真正窗口验证。
    const { pending, failures: recorded } = JSON.parse(await readFile(join(guard, 'launches.json'), 'utf8'))
    return recorded === failures && pending.toString(2).replaceAll('0', '').length === count
  }, `${count} 个启动已持久登记`)

  try {
    const { backup, before } = await rememberRescueBaseline(
      { launch, pageAt, enterNormal, bookmark, quit, preparePortableRescueFixture, snapshot }, { env, home, root })
    assert.ok(before.files[0]?.bytes.length && before.files[3]?.bytes.length, '两份真实 SQLite 业务文件存在')
    release = await holdStartup(join(data, 'locations', 'startup'))

    // 另一窗口一直持有其启动租约，三个真正被杀的宿主不得算成四次失败。
    const live = launch()
    await waitForAttempts(1, 0)
    for (let attempt = 0; attempt < 3; attempt++) {
      const failed = launch()
      await waitForAttempts(2, attempt)
      await endHost(failed, 'SIGKILL', [null, 'SIGKILL'])
    }

    // 先取消，只读页仍可正常关闭，不能激活隐藏的重试路径。
    const rescueHost = launch()
    const rescue = await pageAt(1)
    await openRescue(rescue, home, 3)
    await provePortableReadOnly(rescue, { env, home, backup })
    await capture(rescue, previewImage)
    await clickRetry(rescue)
    await rescue.click('#rescue-cancel')
    assert.equal(await rescue.run('document.querySelector("#rescue-confirmation").open'), false)
    await endHost(rescueHost, 'SIGTERM', [0, null])

    // 接受一次重试并在相同边界中断，不足以宣告启动成功或清零。
    const retryHost = launch()
    const retry = await pageAt(2)
    await openRescue(retry, home, 3)
    await clickRetry(retry)
    await confirmRetry(retry)
    await waitForAttempts(2, 3)
    await endHost(retryHost, 'SIGKILL', [null, 'SIGKILL'])

    launch()
    const second = await pageAt(3)
    await openRescue(second, home, 4)
    assert.deepEqual(await snapshot(), before, '救援没有打开或更新数据库、配置或资源')
    await endHost(live, 'SIGKILL', [null, 'SIGKILL'])
    await release(); release = undefined
    // 锁释放后经用户确认发起重试，重新读到保存过的收藏。
    await clickRetry(second)
    await confirmRetry(second)
    const normal = await pageAt(4)
    await enterNormal(normal)
    assert.equal(await normal.run('window.ssmt4Desktop.recovery'), false)
    await bookmark(normal, false)
    await quit(normal)

    // 再正常重开一次，区别单次允许启动与干净退出后真正复位。
    launch()
    const healthy = await pageAt(5)
    await enterNormal(healthy)
    await bookmark(healthy, false)
    await quit(healthy)
    const clean = await snapshot()

    await proveUnavailableRecord({ home, guard, launch, pageAt, snapshot }, clean)
  } finally {
    // 先释放启动锁，再等待仍登记的宿主退出。
    await release?.()
    await Promise.all([...children].map(stopProcess))
  }
  console.log('通过：连续强杀进入真正只读救援，其他启动不误计，失败重试不清零，正常关窗后恢复普通启动。')
}
