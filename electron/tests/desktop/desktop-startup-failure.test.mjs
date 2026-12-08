import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { access, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

// 独立进程中的失败不会影响正常启动用例的事件监听和退出状态。
test('主窗口装载失败先写故障诊断，再用非零状态退出', { timeout: 5000 }, async t => {
  const held = Promise.withResolvers()
  const { run, closed } = await startMain(t, { loadFailure: new Error('页面资源无法装载'), holdClose: held.promise })
  run.ready.resolve()
  await run.draining.promise
  // 排空开始时必须已经提交原始失败，避免 Rust 监督端只拿到一个空退出码。
  const evidence = run.logged.find(event => event.event === 'window_load_failed')
  assert.equal(evidence.cause, '页面资源无法装载')
  assert.equal(evidence.code, 'ELECTRON_LOAD_WINDOW')
  held.resolve()
  // 装载失败未建立会话，不能让监督者看到干净关闭标记。
  assert.equal(await run.exited.promise, 1)
  await assert.rejects(access(closed), { code: 'ENOENT' })
})

test('独立入口以原 PID、运行时和目录交给宿主，不接受继承的握手或开关', { timeout: 5000 }, async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-direct-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const fixture = new URL('../fixtures/main-electron.mjs', import.meta.url).href
  const main = new URL('../../main.mjs', import.meta.url).href
  // 这些都是启动交接边界上的本机状态，独立入口不能信任继承值。
  const privateKeys = ['SSMT4_METADATA_HANDSHAKE', 'SSMT4_METADATA_PROFILE', 'SSMT4_METADATA_CLOSED_FILE',
    'SSMT4_RESTART_FILE', 'SSMT4_LOG_SOCKET', 'SSMT4_PROTON_SOCKET', 'NODE_OPTIONS']
  // 故障注入也从实际入口交接，不在测试进程内直接调用启动函数。
  const script = `
    import { registerHooks } from 'node:module'
    import { prepareElectron } from ${JSON.stringify(fixture)}
    const run = prepareElectron(process.cwd())
    registerHooks({ resolve(name, context, next) {
      return next(name === 'electron' ? ${JSON.stringify(fixture)} : name, context)
    } })
    process.env.SSMT4_TEST_ENTRY_PID = String(process.pid)
    process.env.NODE_OPTIONS = '--inspect'
    if (process.env.SSMT4_TEST_HANDOFF_FAILURE) {
      process.execve = () => { throw new Error('fixture-private-handoff-input') }
    }
    await import(${JSON.stringify(main)})
    process.exit(await run.exited.promise)
  `
  await mkdir(join(root, 'bin'))
  // 替身记录 execve 之后的进程身份、目录和参数，不执行系统宿主。
  await writeFile(join(root, 'bin/ssmt4-linux'), `#!${process.execPath}
const { env, pid } = process
console.log(JSON.stringify({
  args: process.argv.slice(2), cwd: process.cwd(), electron: env.SSMT4_ELECTRON,
  samePid: Number(env.SSMT4_TEST_ENTRY_PID) === pid,
  leaked: ${JSON.stringify(privateKeys)}.filter(key => key in env),
}))
process.exit(23)
`, { mode: 0o700 })
  const args = ['--input-type=module', '--eval', script, '--', '--remote-debugging-pipe', '--no-sandbox']
  const env = {
    ...process.env, HOME: root, NODE_OPTIONS: undefined, SSMT4_HOST_BINARY: undefined, SSMT4_INSTALLED_LAUNCHER: undefined,
    SSMT4_METADATA_HANDSHAKE: '{}', SSMT4_METADATA_PROFILE: join(root, 'forged'),
    SSMT4_METADATA_CLOSED_FILE: join(root, 'forged-closed'), SSMT4_RESTART_FILE: join(root, 'forged-restart'),
    SSMT4_PROTON_SOCKET: join(root, 'forged-socket'), SSMT4_LOG_SOCKET: 'stdin', SSMT4_ELECTRON: '/wrong-runtime',
    SSMT4_TEST_HANDOFF_FAILURE: undefined,
  }
  const options = { cwd: root, encoding: 'utf8', timeout: 3000, env }
  const result = spawnSync(process.execPath, args, options)
  assert.equal(result.status, 23, result.stderr || result.error?.message)
  assert.deepEqual(JSON.parse(result.stdout), { args: ['desktop'], cwd: root, electron: process.execPath, samePid: true, leaked: [] })

  // 独立入口交接失败时没有 Rust 写者；终端不能出现未分类的异常正文。
  const failed = spawnSync(process.execPath, args, { ...options, env: { ...env, SSMT4_TEST_HANDOFF_FAILURE: '1' } })
  assert.equal(failed.status, 1, failed.stderr || failed.error?.message)
  assert.match(failed.stderr, /ERROR \[electron\] ELECTRON_DESKTOP_HANDOFF/)
  assert.doesNotMatch(failed.stderr, /fixture-private-handoff-input/)
})
