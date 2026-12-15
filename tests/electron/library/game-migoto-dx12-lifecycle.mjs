#!/usr/bin/env node
import { parse } from 'smol-toml'
import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rename, rm, symlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { isAbsolute, join } from 'node:path'
import test from 'node:test'
import { setTimeout } from 'node:timers/promises'
import { parseArgs, promisify } from 'node:util'
import { probeDx12Mount } from './game-migoto-dx12-worker.mjs'
import { planGame, runGame, payloadFailure } from '../fixtures/runtime.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { assertMissing, fixtureFile } from './game-runtime-files.mjs'

// Run as a desktop user with FUSE and the published DLL; add --adapter-ini for the official ZZMIDX12 case:
// node tests/electron/library/game-migoto-dx12-lifecycle.mjs \
//   --bwrap "$(command -v bwrap)" --mergerfs "$(command -v mergerfs)" \
//   --unshare "$(command -v unshare)" --setpriv "$(command -v setpriv)" --bash "$(command -v bash)" \
//   --mount "$(command -v mount)" --stat "$(command -v stat)" --systemctl "$(command -v systemctl)" \
//   --dll /absolute/d3d12.dll --adapter-ini /absolute/d3dx.ini
const mountTools = ['bwrap', 'mergerfs', 'unshare', 'setpriv', 'bash', 'mount', 'stat']
const names = [...mountTools, 'systemctl', 'dll']
const { values: tools } = parseArgs({ options: Object.fromEntries([...names, 'adapter-ini'].map(name => [name, { type: 'string' }])) })
for (const name of names) {
  assert.ok(isAbsolute(tools[name] ?? ''), `--${name} requires an absolute path`)
}
const adapterIni = tools['adapter-ini']
if (adapterIni !== undefined) assert.ok(isAbsolute(adapterIni), '--adapter-ini requires an absolute path')
const pinned = '9f76b68a869246cd40b506d91acfc8ca7ead2dbce10239e3406f9eb5da94c9ad'
const adapterPin = { id: 'zzmidx12', version: 'V0.1.0', sha256: 'c7d1c9eb82fc6b547e3950e16e98033f22edb7112cac3555fca17605d0024c06' }
const exec = promisify(execFile)
// 将同一边界夹具写入两个 .exe 槽，分别模拟 Bridge 和被启动的游戏进程。
// 从标准输入执行时没有包解析根目录，显式绑定工作树的 TOML 解析器。
const sourceText = await readFile(new URL('./game-migoto-dx12-fixture.mjs', import.meta.url), 'utf8')
const fixture = sourceText.replace("'smol-toml'", JSON.stringify(import.meta.resolve('smol-toml')))

async function waitFile(path) {
  // 写入方可能先创建空文件，再发布非空标记。
  for (let attempt = 0; attempt < 200; attempt++) {
    const data = await readFile(path, 'utf8').catch(error => { if (error.code !== 'ENOENT') throw error })
    if (data) return data
    await setTimeout(20)
  }
  throw new Error(`No fixture result at ${path}`)
}

async function gameFixture(t, mode, upstream) {
  // 每个用例保有独立的前缀、外部本体和 Mod 仓，停止仅指向自己的 scope。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-dx12-lifecycle-'))
  const session = join(root, randomUUID().replaceAll('-', ''))
  const stop = () => exec(tools.systemctl, ['--user', 'stop', '--', `ssmt4-game-${session.split('/').at(-1)}.scope`])
  t.after(async () => { await stop().catch(() => {}); await rm(root, { recursive: true, force: true }) })
  const gameDir = join(root, 'external = install'), prefix = join(root, 'prefix'), bins = join(root, 'tools')
  const task = join(root, 'Game', '42')
  await Promise.all([session, prefix, bins].map(path => mkdir(path)))
  await Promise.all(mountTools.map(name => symlink(tools[name], join(bins, name))))
  await fixtureFile(join(task, 'Mod/DX12/Mods', 'opt-in.ini'), 'dx12 only')
  await fixtureFile(join(task, 'Mod/DX11/Mods/dx11.ini'), 'unused')
  await fixtureFile(join(task, 'Mod/DX12/ShaderFixes/example.txt'), 'shader')
  await fixtureFile(join(task, 'Mod/DX12/Mods/.Mods/Outfit.disable/test.ini'), 'disabled')
  await fixtureFile(join(gameDir, 'existing-save'), 'original')
  await fixtureFile(join(gameDir, 'fixture.exe'), fixture)
  await fixtureFile(join(root, 'toolmanifest.vdf'), 'fixture')
  const bridge = join(root, 'local Bridge.exe')
  await fixtureFile(bridge, fixture)
  const registry = `if [[ "$1" == 'C:\\windows\\system32\\reg.exe' ]]; then exit 0; fi`
  const path = JSON.stringify(process.execPath)
  const finish = mode === 'failure' ? 'wait "$!"; status=$?' : 'status=0'
  const umu = mode === 'normal' || mode === 'adapter'
  // 失败模式转交本体退出码，其余模式让真实游戏组跟踪提前退出的包装器。
  const wrapper = `\n${registry}\n${path} --input-type=module - "$@" < "$1" >/dev/null &\n${finish}\nprintf 'wrapper exited' > wrapper-exited\nexit "$status"\n`
  await fixtureFile(join(root, 'proton'), `#!${tools.bash}\nshift${wrapper}`, 0o700)
  if (umu) await fixtureFile(join(bins, 'umu-run'), `#!${tools.bash}${wrapper}`, 0o700)
  const post = join(root, 'post')
  // 后置脚本在宿主视图检查挂载已经撤消，不能使用组内的临时文件。
  await fixtureFile(post, `#!${tools.bash}\nset -e\n[[ ! -e d3d12.dll && ! -e d3dx.ini && ! -e Mods ]]\nprintf 'mount gone' > post-ran\n`, 0o700)
  const gameEnv = join(root, 'game-env'), forbidden = join(root, 'root-env-ran')
  // BASH_ENV 只允许到达降权后的启动器，用标记检测挂载阶段误继承环境。
  await fixtureFile(gameEnv, `if (( EUID == 0 )); then : > ${JSON.stringify(forbidden)}; fi\n`)
  const profile = { launch: { migotoEnabled: true, migotoMode: mode === 'adapter' ? 'zzmidx12' : 'dx12', args: '"space arg" ""', postScript: post,
    env: [{ key: 'TEST_CASE', value: mode }, { key: 'WINEDLLOVERRIDES', value: 'd3d12=b;wininet=b' }, { key: 'BASH_ENV', value: gameEnv }] },
    runtime: { proton: { version: 'custom', directory: root, pressureVessel: umu } } }
  const target = { gameDir, prefix, entry: 'fixture.exe', imported: true }
  const migoto = { importer: 'zzmi', dataDir: root, taskId: '42', dx12Library: tools.dll, options: { arguments: '', executable: bridge },
    dx12: { importer: 'projectbunny', argument: '-fixture-d3d12', sha256: pinned, version: 'v1.3.28' } }
  if (upstream) {
    migoto.dx12.adapter = adapterPin
    migoto.adapterIni = join(root, 'package', 'd3dx.ini')
    await fixtureFile(migoto.adapterIni, upstream)
  }
  const runtimePath = process.env.PATH
  // 仅在本用例选择指定二进制；父级和其他测试恢复原有搜索路径。
  process.env.PATH = `${bins}:/usr/bin:/bin`
  t.after(() => { process.env.PATH = runtimePath })
  const plan = await planGame(root, { config: readLaunchRequest(profile), target, migoto })
  return { plan, gameDir, target, session, stop, forbidden }
}

for (const mode of ['normal', 'failure', 'stop', ...(adapterIni ? ['adapter'] : [])]) {
  test(`真实 DX12 写入会话：${mode}`, { timeout: 12000 }, async t => {
    const dll = await readFile(tools.dll)
    assert.equal(createHash('sha256').update(dll).digest('hex'), pinned)
    const upstream = mode === 'adapter' ? await readFile(adapterIni) : undefined
    if (upstream) assert.equal(createHash('sha256').update(upstream).digest('hex'), adapterPin.sha256)
    const { plan, gameDir, target, session, stop, forbidden } = await gameFixture(t, mode, upstream)
    const result = runGame(plan, { target, session }, {}).then(() => null, error => error)
    // 失败模式的包装器需要等待子进程，其他模式故意在发布启动标志前后退出。
    if (mode !== 'failure') assert.equal(await waitFile(join(gameDir, 'wrapper-exited')), 'wrapper exited')
    assert.equal(await waitFile(join(gameDir, 'started')), 'view ready')
    const save = await readFile(join(gameDir, 'existing-save'), 'utf8')
    const stagedConfig = await readFile(plan.bridge.path, 'utf8')
    const config = structuredClone(parse(stagedConfig))
    assert.equal(save, 'updated')
    assert.deepEqual(config, plan.bridge.config)
    if (upstream) {
      const ini = upstream.toString('utf8')
      // ZIP 中的原件使用 CRLF；不能拿 Git 工作树里的 LF 文本当作发行包内容。
      const loader = ini.indexOf('[Loader]\r\n'), include = ini.indexOf('[Include]\r\n')
      assert.ok(loader >= 0 && include > loader)
      const staged = await readFile(join(plan.bridge.root, 'runtime', 'd3dx.ini'), 'utf8')
      assert.equal(staged, `${ini.slice(0, loader)}[Loader]\r\ntarget = fixture.exe\r\n\r\n${ini.slice(include)}`)
    }
    // 宿主视图未安装代理文件，后台游戏在组内仍可使用它。
    for (const slot of ['d3d12.dll', 'd3dx.ini', 'Mods', 'post-ran']) {
      await assertMissing(join(gameDir, slot))
    }
    if (mode === 'stop') {
      // 复用宿主的停止标志，确认停止是明确操作而非兼容层异常退出。
      await fixtureFile(join(session, 'stopping'))
      await stop()
      assert.equal(await waitFile(join(gameDir, 'term')), 'view alive on SIGTERM')
    } else {
      // 放行前，包装器退出不能触发卸载或关闭 Bridge 的配置目录。
      await fixtureFile(join(gameDir, 'continue'), 'continue')
      assert.equal(await waitFile(join(gameDir, 'background-finished')), 'view still alive after wrapper exit')
    }
    const outcome = await result
    assert.equal(outcome, mode === 'failure' ? payloadFailure : null, outcome?.stack)
    const exited = await readFile(join(gameDir, 'wrapper-exited'), 'utf8')
    const postRan = await readFile(join(gameDir, 'post-ran'), 'utf8')
    assert.equal(exited, 'wrapper exited')
    assert.equal(postRan, 'mount gone')
    await assertMissing(plan.bridge.path)
    await assertMissing(forbidden)
    if (upstream) assert.deepEqual(await readFile(plan.dx12.adapter.source), upstream)
  })
}

test('已登记入口被替换后，临时挂载不会启动新本体', async t => {
  const { plan, gameDir, target, session } = await gameFixture(t, 'normal')
  const entry = join(gameDir, target.entry)
  // 路径保留不变而 inode 变更，不能靠规范路径字符串接受换掉的正文。
  await rename(entry, `${entry}.original`).then(() => fixtureFile(entry, 'replacement'))
  await assert.rejects(runGame(plan, { target, session }, {}), /暂存期间发生变化/)
  const contents = await readFile(entry, 'utf8')
  assert.equal(contents, 'replacement')
  await assertMissing(join(gameDir, 'wrapper-exited'))
})

test('只读重检在临时目录使用相同的真实 FUSE 和降权路径', async t => {
  await gameFixture(t, 'normal')
  await probeDx12Mount()
})
