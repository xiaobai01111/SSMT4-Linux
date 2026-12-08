import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdir, readFile, readdir, readlink, realpath, rename, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { promisify } from 'node:util'
import { until } from './desktop-probe-cdp.mjs'
import { stopProcess } from './desktop-probe-display.mjs'
import { assertTextFile } from './desktop-probe-files.mjs'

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
  const profile = join(home, '.SSMT4-Linux/electron'), original = join(home, 'held-profile'), other = join(home, 'replacement')
  await enterNormal(first)
  await bookmark(first, true)
  // 第二个持有者不能以另一个 Chromium 路径取得同一档案的写授权。
  const competing = execute('flock', ['--nonblock', profile, '/bin/true'], { env })
  await assert.rejects(competing, { code: 1 })
  await changeProfileDirectory(profile, original)
  // 独立的 Chromium 存储写入探针，覆盖不经过启动器保存协议的延迟刷盘；不冒充业务成功。
  await first.run(`localStorage.setItem('fixture-live-profile', 'after-switch')`)
  await quit(first, 1)
  assert.notEqual((await status()).clean, true)
  const replacement = await readdir(profile)
  assert.deepEqual(replacement, ['device-marker'])
  // 正常收尾必须释放旧 inode 的锁；不能只探测替代目录是否可加锁。
  try {
    await execute('flock', ['--nonblock', original, '/bin/true'], { env })
    await assertTextFile(join(profile, 'device-marker'), 'replacement')
    await rename(profile, other)
    await rename(original, profile)
  } catch (cause) {
    throw new Error('无法核对替代目录并接回已解锁的原档案', { cause })
  }
  // 重开验证原档案中保留了真正的浏览器刷盘，不从替代目录读回。
  start()
  const second = await pageAt(1)
  await enterNormal(second)
  await bookmark(second, false)
  assert.equal(await second.run(`localStorage.getItem('fixture-live-profile')`), 'after-switch')
  await quit(second)
  assert.equal((await status()).clean, true)
  // 锁冲突和无法映射都仅允许启动临时档案，不应留下干净回执。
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
    assert.equal(String((await once(holder.stdout, 'data', { signal: AbortSignal.timeout(5000) }))[0]).trim(), 'ready')
    await verifyRescue(2, '另一个启动器窗口正在使用个人档案')
  } finally {
    holder.stdin.end()
    await released
  }
  // 只让夹具中的映射能力探测失败，不改变系统策略、权限或原档案。
  const restricted = join(home, 'no-profile-mapping'), paths = env.PATH
  try {
    await mkdir(restricted)
    await writeFile(join(restricted, 'bwrap'), '#!/bin/sh\nexit 1\n', { mode: 0o700, flag: 'wx' })
  } catch (cause) {
    throw new Error('无法建立独立的映射能力故障夹具', { cause })
  }
  env.PATH = `${restricted}:${paths}`
  try { await verifyRescue(3, '启动器无法安全打开个人档案') }
  finally { env.PATH = paths }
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
  console.log('通过：普通窗口换目录后替代目录未变、未签干净回执；原档案重开可读，直接启动由原生宿主收尾。')
}
