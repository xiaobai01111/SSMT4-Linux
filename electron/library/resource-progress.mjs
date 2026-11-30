import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { helperEnv, helperFailure } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'

// 旧整数保留原始十进制文本，点分版本本身已经是字符串。
export function resourceReply(line) {
  return JSON.parse(line, (_key, value, context) => typeof value === 'number' ? context.source : value)
}

async function readUpdate(stream, games, notify) {
  let receipt
  // 每条进度单独消费，运行时间和已处理项数不占用最终回执的缓冲区。
  for await (const line of createInterface({ input: stream, crlfDelay: Infinity })) {
    const item = resourceReply(line)
    if (item.package) receipt = item
    else if (item.manifests !== undefined) notify({ total: Number(item.manifests) + games })
    else notify(item)
  }
  return receipt
}

export async function applyResources(root, candidate, notify, id = randomUUID()) {
  const args = ['resource-update', 'apply', candidate.commit, candidate.origin]
  const child = spawn(helperPath(root), args, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...helperEnv(id), SSMT4_RESOURCE_PROGRESS: '1' } })
  let stderr = ''
  // 原生错误在 stderr 最后一行；只保留有限尾部供诊断号核对。
  child.stderr.setEncoding('utf8').on('data', chunk => { stderr = (stderr + chunk).slice(-65536) })
  // 流末行可能晚于进程退出，须同时等到回执和退出状态。
  const [[code, signal], result] = await Promise.all([
    once(child, 'close').catch(error => [error.code]),
    readUpdate(child.stdout, Object.keys(candidate.games).length, notify),
  ])
  if (code === 0 && result) return result
  throw helperFailure(stderr, id, signal ?? code)
}
