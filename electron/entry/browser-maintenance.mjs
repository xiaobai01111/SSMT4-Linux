import { createReadStream } from 'node:fs'
import { isAbsolute } from 'node:path'
import { maintainBrowser, startMaintenance } from '../../src/windows/browserMaintenance.ts'

const profile = process.env.SSMT4_BROWSER_MAINTENANCE_PROFILE
const limit = 16 * 1024 * 1024

async function input() {
  // 限制全部分片的字节总数，超限立即终止，不再尝试解码。
  let size = 0
  const chunks = []
  // Rust 从私有文件传入请求；载荷和安装路径都不经过渲染器参数。
  for await (const chunk of createReadStream(null, { fd: 0, autoClose: false })) {
    size += chunk.length
    if (size > limit) throw new Error('BROWSER_STORAGE_INPUT')
    chunks.push(chunk)
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'))
}

async function run() {
  if (!profile || !isAbsolute(profile)) throw new Error('BROWSER_STORAGE_PROFILE')
  const result = await maintainBrowser(profile, input())
  // 先确认完整写入再退出，父进程不会把半条 JSON 当作有效快照。
  await new Promise((resolve, reject) => process.stdout.write(JSON.stringify(result), error => error ? reject(error) : resolve()))
}

startMaintenance(run)
