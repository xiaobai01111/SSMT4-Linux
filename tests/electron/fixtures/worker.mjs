import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { host, runtimeQuery } from './native.mjs'

const [, , action, session] = process.argv
const input = JSON.parse(readFileSync(0, 'utf8'))
// 测试夹具统一只读查询与真实启动的命令行，后端始终使用自己的协议。
if (action === 'launch') {
  // 保留真实终态与两个协议流，测试端不代为分类退出原因。
  const result = spawnSync(host, ['game-runtime-worker', action, session], {
    input: JSON.stringify(input), stdio: ['pipe', 'inherit', 'inherit'],
  })
  process.exitCode = result.status ?? 1
} else {
  if (action === 'preview') input.inherited = process.env
  try { process.stdout.write(JSON.stringify(runtimeQuery(action, input))) }
  catch (error) {
    process.stderr.write(error.message)
    process.exitCode = 1
  }
}
