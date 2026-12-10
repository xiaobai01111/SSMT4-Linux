import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, readFile, rm, stat, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { PassThrough } from 'node:stream'
import { buffer } from 'node:stream/consumers'
import test from 'node:test'
import { diagnostics } from '../../library/game-runtime/capture/diagnostics.mjs'
import { processStatus } from '../../library/game-runtime/process-status.mjs'

const capacity = 4 * 1024 * 1024

async function fixture(t) {
  const directory = await mkdtemp(join(tmpdir(), 'runtime-raw-'))
  // 所有路径和链接只属于当前夹具，不能碰到开发机保存的原始日志。
  t.after(() => rm(directory, { recursive: true, force: true }))
  return directory
}

async function run(directory, script, blocked = false) {
  const { dev, ino } = await stat(directory, { bigint: true })
  const settings = { rawOutput: { directory, device: String(dev), inode: String(ino), stem: 'fixture' } }
  const plan = { config: { runtime: { mode: 'native' }, launch: { env: [] } }, env: {}, command: [process.execPath],
    commandRole: 'application', files: { executable: process.execPath, cwd: directory } }
  // 写端隔离于真实游戏管道；测试不主动使原始输出进入背压。
  const wire = new PassThrough(blocked ? { highWaterMark: 1 } : undefined)
  const capture = await diagnostics(plan, settings, null, wire)
  const child = spawn(process.execPath, ['-e', script], { env: capture.env, stdio: ['ignore', 'pipe', 'pipe'] })
  // 等待监督器冲刷统计，再结束协议写端，避免提前退出丢失采集尾部。
  const status = await processStatus(child, capture)
  wire.end()
  // 读取实际终帧与退出状态，不能由测试输入推断写入是否完成。
  const frames = (await buffer(wire)).toString().trimEnd().split('\n').map(JSON.parse)
  return { status, frames, counts: frames.at(-1) }
}

test('统一采集背压时仍逐字节保存独立的原始输出', async t => {
  const root = await fixture(t)
  // 背压下普通行不会进入统一日志；原始文件还须保留非 UTF-8 字节和未换行尾部。
  const { status, counts } = await run(root, String.raw`
    process.stdout.end(Buffer.concat([Buffer.from('info: burst\n'.repeat(4096)), Buffer.from([255, 0, 65])]))
    process.stderr.end('error: 原始诊断\n')
  `, true)
  assert.equal(status, 0)
  assert.ok(counts.discarded > 1)
  assert.deepEqual(counts.rawOutput, { truncated: false, incomplete: false })
  const stdout = await readFile(join(root, 'fixture.stdout.log'))
  const stderr = await readFile(join(root, 'fixture.stderr.log'))
  assert.deepEqual(stdout, Buffer.concat([Buffer.from('info: burst\n'.repeat(4096)), Buffer.from([255, 0, 65])]))
  assert.deepEqual(stderr, Buffer.from('error: 原始诊断\n'))
})

test('刚好写满时不误报截断；空的另一条管道不创建文件', async t => {
  const root = await fixture(t)
  // 准确区分刚好写满与下一字节被拒收，不能只看剩余额度是否为零。
  const { status, counts } = await run(root, `process.stdout.end(Buffer.alloc(${capacity}, 65))`)
  assert.equal(status, 0)
  assert.deepEqual(counts.rawOutput, { truncated: false, incomplete: false })
  const { size } = await stat(join(root, 'fixture.stdout.log'))
  assert.equal(size, capacity)
  await assert.rejects(() => stat(join(root, 'fixture.stderr.log')), { code: 'ENOENT' })
})

test('文件打开失败不覆盖旧内容，不影响另一条流和真实退出状态', async t => {
  const root = await fixture(t)
  const previous = join(root, 'previous')
  // 用真实碰撞触发独占打开失败，目标文件绝不能被截断或追加。
  await writeFile(previous, 'existing').catch(cause => { throw new Error('无法准备已存在的日志夹具', { cause }) })
  await symlink(previous, join(root, 'fixture.stdout.log'))
  // stdout 原始写入失败；统一日志仍应收到其事件，stderr 原始输出仍应完整保存。
  const { status, frames, counts } = await run(root, String.raw`
    process.stdout.end('info: stdout still collected\n')
    process.stderr.end('warning: stderr still saved\n')
    process.exitCode = 7
  `)
  const untouched = await readFile(previous, 'utf8')
  const stderr = await readFile(join(root, 'fixture.stderr.log'), 'utf8')
  assert.equal(status, 7)
  assert.equal(untouched, 'existing')
  assert.equal(stderr, 'warning: stderr still saved\n')
  assert.ok(frames.some(frame => frame.event?.module === 'application.stdout' && frame.event.message === 'info: stdout still collected'))
  assert.ok(frames.some(frame => frame.event?.module === 'application.stderr' && frame.event.message === 'warning: stderr still saved'))
  assert.deepEqual(counts.rawOutput, { truncated: false, incomplete: true })
})
