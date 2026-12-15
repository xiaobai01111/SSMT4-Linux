import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdir, readFile, readdir, readlink, realpath, rename, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { promisify } from 'node:util'
import { browserProfilePath } from './metadata-browser-archive.mjs'
import { until } from '../common/desktop-probe-cdp.mjs'
import { stopProcess } from '../common/desktop-probe-display.mjs'
import { assertTextFile } from '../common/desktop-probe-files.mjs'

const execute = promisify(execFile)

async function changeProfileDirectory(profile, original) {
  try {
    await rename(profile, original)
    await mkdir(profile, { mode: 0o700 })
    await writeFile(join(profile, 'device-marker'), 'replacement', { flag: 'wx' })
  } catch (cause) {
    throw new Error('无法替换本轮专用 Chromium 档案目录', { cause })
  }
}

export async function liveProfile(first, { home, root, env, start, pageAt, enterNormal, bookmark, quit, status }) {
  const profile = browserProfilePath(env), legacy = join(home, '.SSMT4-Linux/electron')
  await enterNormal(first)
  await bookmark(first, true)
  // 第二个持有者不能以另一个 Chromium 路径取得同一档案的写授权。
  const competing = execute('flock', ['--nonblock', profile, '/bin/true'], { env })
  await assert.rejects(competing, { code: 1 })
  // 夹具先造出旧位置再做换件，避免用从未存在的路径验证刷盘隔离。
  await mkdir(legacy, { mode: 0o700 })
  await changeProfileDirectory(legacy, join(home, 'old-data-profile'))
  // 持续使用正式档案；旧数据路径换成别的目录也不接收 Chromium 的延迟刷盘。
  await first.run(`localStorage.setItem('fixture-live-profile', 'after-switch')`)
  await quit(first)
  assert.equal((await status()).clean, true)
  assert.deepEqual(await readdir(legacy), ['device-marker'])
  await assertTextFile(join(legacy, 'device-marker'), 'replacement')
  // 正常收尾释放正式档案的目录锁，重开应读回直接持久化的值。
  await execute('flock', ['--nonblock', profile, '/bin/true'], { env })
  start()
  const second = await pageAt(1)
  await enterNormal(second)
  await bookmark(second, false)
  assert.equal(await second.run(`localStorage.getItem('fixture-live-profile')`), 'after-switch')
  await quit(second)
  assert.equal((await status()).clean, true)
  // 锁冲突或固定档案被换走时仅打开临时窗口，不签发干净回执。
  async function verifyRescue(round, reason) {
    start()
    const rescue = await pageAt(round)
    await enterNormal(rescue)
    assert.ok(await rescue.run('window.ssmt4Desktop.recovery && window.ssmt4Desktop.startupIssue'))
    await rescue.click('#data-recovery-startup + button')
    await until(() => rescue.run(`document.body.innerText.includes(${JSON.stringify(reason)})`), '临时档案的原因与处理建议')
    await quit(rescue)
    assert.notEqual((await status()).clean, true)
  }
  // 持有者在整个窗口验收期间阻止档案写入；stdin EOF 才释放它。
  const holder = spawn('flock', ['--exclusive', '--no-fork', profile, 'sh', '-c', 'echo ready; exec cat >/dev/null'], { env })
  const released = once(holder, 'exit')
  try {
    // 只有锁内的命令能发出 ready；进程已启动不代表它已取得锁。
    assert.equal(String((await once(holder.stdout, 'data', { signal: AbortSignal.timeout(5000) }))[0]).trim(), 'ready')
    await verifyRescue(2, '另一个启动器窗口正在使用个人档案')
  } finally {
    holder.stdin.end()
    await released
  }
  const parked = join(home, 'parked-profile')
  await changeProfileDirectory(profile, parked)
  try {
    await verifyRescue(3, '启动器无法安全打开个人档案')
    assert.deepEqual(await readdir(profile), ['device-marker'])
  } finally {
    await rename(profile, join(home, 'unexpected-profile'))
    await rename(parked, profile)
  }
  // 直启不用调试管道：观察同一 PID 转为宿主，再等待真正映射到私有显示器的窗口。
  const index = new DatabaseSync(join(home, '.SSMT4-Linux/Metadata/index.sqlite3'), { readOnly: true })
  try {
    const observation = index.prepare(`SELECT json_extract(value, '$.closed') AS closed FROM state
      WHERE name GLOB 'browser-observation-*' AND json_extract(value, '$.session') = ?`)
    const host = await realpath(env.SSMT4_HOST_BINARY)
    // 覆盖回读正式开始以及仅能看到窗口就发退出信号的两个时点。
    for (const waitForStart of [true, false]) {
      const previous = (await status()).sessionId
      const direct = spawn(env.SSMT4_TEST_ELECTRON || 'electron', ['.'], {
        cwd: root, env: { ...env, XDG_SESSION_TYPE: 'x11' }, stdio: ['ignore', 'ignore', 'inherit'],
      })
      try {
        await until(async () => await readlink(`/proc/${direct.pid}/exe`) === host, '直启进程交接给原生宿主')
        await until(async () => {
          if (direct.exitCode !== null || direct.signalCode !== null) throw new Error(`直启宿主提前退出：${direct.exitCode ?? direct.signalCode}`)
          try { return (await execute('xdotool', ['search', '--onlyvisible', '--name', 'SSMT4-Linux'], { env })).stdout.trim() }
          catch (error) { if (error.code === 1) return false; throw error }
        }, '直启桌面的可见窗口')
        if (waitForStart) await until(async () => {
          const { sessionId } = await status()
          return sessionId !== previous && observation.get(sessionId)?.closed === 0
        }, '本轮窗口实际完成浏览器启动观测')
        // 先登记退出监听，避免直启宿主收尾过快而丢失真实状态码。
        const ended = once(direct, 'exit', { signal: AbortSignal.timeout(15_000) })
        direct.kill('SIGTERM')
        assert.deepEqual(await ended, [0, null])
        const report = await status()
        assert.notEqual(report.sessionId, previous)
        if (waitForStart) assert.equal(report.clean, true)
        // 可见不代表浏览器已就绪；只有本轮真正完成封存，才允许报告干净。
        if (report.clean) assert.equal(observation.get(report.sessionId)?.closed, 1)
      } finally { await stopProcess(direct) }
    }
  } finally { index.close() }
  console.log('通过：旧档案目录换件不影响固定档案，遇到锁或固定目录换件时进入临时窗口；直接启动由原生宿主收尾。')
}
