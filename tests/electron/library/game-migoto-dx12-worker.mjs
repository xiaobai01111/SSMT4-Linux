import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { rm } from 'node:fs/promises'
import { host, LaunchError, runtimeQuery } from '../fixtures/native.mjs'
import { fixtureIo } from './game-runtime-files.mjs'

// 用真实宿主的调试入口验证会话文件。测试不提供任何写入目标。
export async function stageSession(t, plan, environment = {}) {
  // 先编码请求，避免格式错误时让已经启动的宿主继续等待输入。
  const request = JSON.stringify(plan)
  const output = await new Promise((resolve, reject) => {
    const child = execFile(host, ['game-runtime-worker', 'stage', ''], {
      env: { ...process.env, ...environment },
      timeout: 10000,
    }, (error, stdout) => error ? reject(error) : resolve(stdout))
    child.stdin.on('error', reject)
    // 执行器一次读取整个请求，写完后必须给标准输入发送 EOF。
    child.stdin.end(request)
  })
  const stage = JSON.parse(output)
  // 只清理宿主已成功交付、并且与本次预览相符的临时目录。
  assert.match(stage.root, /^\/tmp\/ssmt4-dx12-[0-9a-f-]{36}$/)
  assert.equal(stage.root, plan.bridge.root)
  t.after(() => fixtureIo(rm, stage.root, { recursive: true, force: true }))
  return stage
}

// 分项预检使用只读 IPC，覆盖未实际挂载的设备。
export const dx12Config = async ({ entry, adapter, settings }) => runtimeQuery('dx12-ini', { entry, adapter, settings })
export const checkAssets = async directory => runtimeQuery('dx12-assets', { directory })
export const probeDx12Mount = async () => runtimeQuery('dx12-probe', {})
export const verifyOvertone = async ({ root, pin, compiler }) => runtimeQuery('migoto-files', { kind: 'overtone', source: root, pin, compiler })

// 原版与托管插件是两份独立摘要，分别断言失败原因。
export const addonName = 'wwmi_dx12.addon64'
export const originalId = 'wwmi-dx12'
export const originalPackage = snapshot => runtimeQuery('selection', { part: 'package', snapshot })
export const originalCore = async input => runtimeQuery('migoto-files', { ...input, kind: 'core' })
export const verifyOriginalPackage = async input => runtimeQuery('migoto-files', { kind: 'addon', source: input.root, sha256: input.runtimeSha256 })
export const verifyManagedReshade = async input => runtimeQuery('migoto-files', { kind: 'reshade', source: input.path, sha256: input.runtimeSha256 })
export const reshadeHost = async (executable, prefix) => runtimeQuery('reshade-host', { executable, prefix })

// 仅转发给宿主的挂载入口，命令、工作区和终态均由 Rust 决定。
export function runDx12Scope(session, input) {
  const request = JSON.stringify(input) + '\n'
  return new Promise((resolve, reject) => {
    const child = execFile(host, ['game-runtime-worker', 'mount', session ?? ''], (cause, stdout, stderr) => {
      // 只有宿主明确标记的错误属于业务回执。
      if (cause) return reject(new LaunchError(stderr.replace(/^SSMT4_GAME_FAILURE: /, '').trim(), { cause }))
      try {
        resolve(JSON.parse(stdout.trim().split('\n').at(-1)))
      } catch (error) {
        reject(error)
      }
    })
    // 宿主可先拒绝会话并关闭标准输入，退出回执会提供业务错误。
    child.stdin.on('error', () => {})
    child.stdin.end(request)
  })
}
