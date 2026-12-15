import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

export class LaunchError extends Error {}

// 源码测试使用同一工作树的调试构建。
export const host = process.env.SSMT4_GAME_HOST || fileURLToPath(new URL('../../../target/debug/ssmt4-linux', import.meta.url))
export function runtimeQuery(op, input, environment = {}) {
  // 始终使用标准流交付配置。拒绝把私有管道或启动参数带进错误回执。
  let result
  try {
    const reply = spawnSync(host, ['game-runtime-query'], {
      input: JSON.stringify({ ...input, op }) + '\n', encoding: 'utf8', maxBuffer: 16 * 1024 * 1024, timeout: 30000,
      env: { ...process.env, ...environment, SSMT4_NATIVE_LOG_PIPE: undefined, SSMT4_DESKTOP_BUSINESS: undefined },
    })
    if (reply.status !== 0) throw reply.error ?? new Error('game-runtime-query')
    result = JSON.parse(reply.stdout)
  } catch (cause) {
    throw new LaunchError('游戏启动服务不可用。', { cause })
  }
  // 业务错误由宿主生成，保持与直接调用后端时一致的提示。
  if (result.error) throw new LaunchError(result.error)
  return result.value
}
