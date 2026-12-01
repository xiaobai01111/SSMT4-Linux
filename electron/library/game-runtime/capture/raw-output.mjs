import { constants, createWriteStream } from 'node:fs'
import { open } from 'node:fs/promises'
import { finished } from 'node:stream/promises'

const limit = 4 * 1024 * 1024

function prefix(path, state) {
  let remaining = limit, writer, drained
  return {
    append(bytes) {
      if (writer?.destroyed) return
      const length = Math.min(bytes.length, remaining)
      // 恰好用完额度不算截断，只有后续字节未能保存才报告超限。
      if (length < bytes.length) state.truncated = true
      if (!length) return
      if (!writer) {
        // 有正文才创建文件；独占打开不覆盖旧会话，也不沿叶子链接写入。
        writer = createWriteStream(path, { flags: 'wx', mode: 0o600 })
        drained = finished(writer, { cleanup: true }).catch(() => { state.incomplete = true })
      }
      // 不暂停游戏管道等待磁盘，累计排队的字节也不能超过本文件的额度。
      writer.write(length === bytes.length ? bytes : bytes.subarray(0, length))
      remaining -= length
    },
    end() {
      if (writer && !writer.destroyed) writer.end()
      return drained
    },
  }
}

async function pin({ directory, device, inode }) {
  const handle = await open(directory, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW)
  try {
    const info = await handle.stat({ bigint: true })
    // Rust 已验证固定日志目录，跨进程只接受同一个目录身份。
    if (info.dev.toString() !== device || info.ino.toString() !== inode) throw new Error('原始游戏日志目录已更换')
    return handle
  } catch (error) {
    await handle.close()
    throw error
  }
}

export async function captureRawOutput(target) {
  const dir = await pin(target)
  const state = { truncated: false, incomplete: false }
  // 文件打开绑定正在持有的目录描述符，不再解析可能被替换的路径。
  const base = `/proc/self/fd/${dir.fd}/${target.stem}`
  const stdout = prefix(base + '.stdout.log', state), stderr = prefix(base + '.stderr.log', state)
  return {
    stdout, stderr,
    async finish(pipeEof) {
      await Promise.all([stdout.end(), stderr.end()])
      await dir.close().catch(() => { state.incomplete = true })
      // 包装器退出不等于两个管道结束，晚于现有退出窗口的输出没有被读到。
      if (pipeEof && (!pipeEof.stdout || !pipeEof.stderr)) state.incomplete = true
      return state
    },
  }
}
