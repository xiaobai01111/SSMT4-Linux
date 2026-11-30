import { spawn } from 'node:child_process'
import { readFile, rename, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { setTimeout } from 'node:timers/promises'
import { LaunchError } from './environment.mjs'

const unavailable = '无法建立游戏会话：需要可用的 systemd 用户服务和 cgroup v2。'
const mount = '/sys/fs/cgroup'
export const payloadFailure = Symbol('payload failure already reported')
const ownerFd = Number(process.env.SSMT4_GAME_OWNER_FD)
delete process.env.SSMT4_GAME_OWNER_FD

export function withoutOwner(stdio) {
  // libuv 的 'ignore' 不关闭额外继承的描述符；用已消费的 stdin 覆盖租约槽位。
  // 否则游戏或后置脚本派生的进程可能在隔离组退场后继续持有租约。
  if (ownerFd >= 3) stdio[ownerFd] = 0
  return stdio
}

function unit(session) {
  const token = basename(session ?? '')
  if (!/^[0-9a-f]{32}$/.test(token)) throw new LaunchError(unavailable)
  return `ssmt4-game-${token}.scope`
}

async function optional(path) {
  return readFile(path, 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw error
  })
}

export async function publishScope(session) {
  const expected = unit(session)
  try {
    const membership = await readFile('/proc/self/cgroup', 'utf8')
    const group = /^0::(\/[^\n]+)$/m.exec(membership)?.[1]
    if (!group || basename(group) !== expected) throw new LaunchError(unavailable)
    // 父执行器只在组身份原子发布后才发送游戏命令；提前退出不会留下未登记的游戏。
    const pending = join(session, 'cgroup.tmp')
    await writeFile(pending, group, { flag: 'wx', mode: 0o600 })
    await rename(pending, join(session, 'cgroup'))
  } catch (cause) {
    if (cause instanceof LaunchError) throw cause
    throw new LaunchError(unavailable, { cause })
  }
}

async function waitEmpty(group) {
  const events = join(mount, group, 'cgroup.events')
  // 包装器退出不等于组内进程退出；即使 setsid 或父进程退出，仍会被计入。
  for (;;) {
    // 内核可在文件已打开、读取尚未开始时回收空组。
    const state = await optional(events).catch(error => {
      if (error.code === 'ENODEV') return 'populated 0\n'
      throw error
    })
    if (state === undefined || state.startsWith('populated 0\n')) return
    if (!state.startsWith('populated 1\n')) throw new LaunchError('无法确认游戏会话的进程状态。')
    await setTimeout(100)
  }
}

function startScope(session) {
  // scope 保留图形会话环境和私有日志管道；参数始终逐项传递，不经过 shell。
  const child = spawn('systemd-run', ['--user', '--scope', '--quiet', '--collect', '--no-ask-password',
    '--property=TimeoutStopSec=2s', '--property=KillMode=control-group', `--unit=${unit(session)}`,
    '--', process.execPath, process.argv[1], 'payload', session], { stdio: withoutOwner(['pipe', 'inherit', 'inherit']) })
  let inputError
  let finished = false
  const finish = result => { finished = true; return result }
  const exited = new Promise(resolve => {
    child.once('error', cause => resolve(finish({ cause })))
    child.once('exit', (code, signal) => resolve(finish({ code, signal })))
  })
  // 先保存管道错误，再由已观察到的子进程结局决定是否报告；停止途中关闭 stdin 是正常的。
  child.stdin.on('error', error => { inputError = error })
  return { child, exited, finished: () => finished, inputError: () => inputError }
}

async function admit(session, finished) {
  for (;;) {
    const group = await optional(join(session, 'cgroup'))
    if (group) return group
    if (finished()) return
    await setTimeout(20)
  }
}

export async function runScope(session, input) {
  // 编码失败时不得先启动一个等待命令的 scope。
  const request = JSON.stringify(input)
  const { child, exited, finished, inputError } = startScope(session)
  let group
  try {
    group = await admit(session, finished)
  } finally {
    child.stdin.end(group ? request : undefined)
  }
  const { code, signal, cause } = await exited
  if (!group) throw new LaunchError(unavailable, { cause })
  await waitEmpty(group)
  if (await optional(join(session, 'stopping')) !== undefined) return { cleanup: true }
  if (signal) throw new LaunchError(`游戏会话异常退出（${signal}）。`)
  if (code === 0 && inputError()) throw inputError()
  // 2 表示游戏命令已退出但结果非零，仍须执行后置脚本；错误原文已经由子执行器报告。
  return { cleanup: code === 0 || code === 2, failed: code !== 0 }
}
