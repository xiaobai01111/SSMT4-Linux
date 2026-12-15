import { execFile } from 'node:child_process'
import { host, LaunchError, runtimeQuery } from './native.mjs'

// 所有集成用例走实际 Rust 命令，测试仅负责收发 JSON。
export async function planGame(_root, { config, ...request }) {
  // 与宿主从导入器取得游戏标识的入口一致，夹具可单独指定游戏。
  if (request.migoto) request.migoto = { gameId: 'fixture-game', ...request.migoto }
  return runtimeQuery('prepare', { ...request, profile: config, execute: request.execute ?? true, inherited: process.env })
}

export async function gameFiles(target, profile, lockedPrefix) {
  return runtimeQuery('files', { profile, target, lockedPrefix })
}

export const payloadFailure = Symbol('游戏进程退出失败')

// JSON 只经标准输入提交，参数中的空格和换行保持原样。
function invoke(action, input, session = '') {
  return new Promise((resolve, reject) => {
    const child = execFile(host, ['game-runtime-worker', action, session], { maxBuffer: 16 * 1024 * 1024 }, (error, stdout, stderr) => {
      try {
        // 失败路径也可能交付阶段和退出帧，需要先读完再断言。
        const frames = stdout.trim().split('\n').filter(Boolean).map(line => JSON.parse(line))
        resolve({ error, frames, stderr })
      } catch (cause) { reject(cause) }
    })
    child.stdin.end(JSON.stringify(input))
  })
}

export async function runPayload(plan, { target, pre, settings }, report) {
  const { frames, error, stderr } = await invoke('direct', { plan, target, pre, diagnostics: settings })
  report.stage = frames.at(-1)?.stage
  if (error) throw new LaunchError(stderr, { cause: error })
}

export async function runGame(plan, { session, target, settings }) {
  const { error, stderr } = await invoke('launch', { plan, target, diagnostics: settings }, session)
  if (error && /游戏退出失败/.test(stderr)) throw payloadFailure
  if (error) throw new LaunchError(stderr, { cause: error })
}

// 允许非零退出，以便直接断言采集器记录的信号、阶段和 EOF。
export async function captureFrames(plan, diagnostics, target) {
  const { frames, stderr } = await invoke('direct', { plan, target, diagnostics })
  if (!frames.some(frame => frame.kind === 'exit')) throw new Error(stderr)
  return frames
}
