import { readFileSync, writeSync } from 'node:fs'
import { runScope } from './scope.mjs'
import { LaunchError } from './environment.mjs'

if (process.argv[2] === 'payload') {
  // systemd 将同一个入口重启于游戏组内，复用标准的启动阶段和日志回执。
  await import('./worker.mjs')
} else {
  try {
    // 此进程留在组外，等待实际子孙退出；不让其 FUSE 挂载自身延长游戏组。
    const { failed, cleanup } = await runScope(process.argv[3], JSON.parse(readFileSync(0, 'utf8')))
    process.exitCode = failed ? (cleanup ? 21 : 22) : 20
  } catch (error) {
    if (error instanceof LaunchError) writeSync(2, `SSMT4_GAME_FAILURE: ${error.message}\n`)
    process.exitCode = 22
  }
}
