// 游戏和脚本的标准错误可能含私有路径、环境变量及命令行。只将固定类别传给 Rust。
const reasons = [
  [/error while loading shared libraries|cannot open shared object file/i, 'missingSharedLibrary', '缺少共享库'],
  [/permission denied|operation not permitted/i, 'permissionDenied', '权限不足'],
  [/no space left on device/i, 'diskFull', '磁盘空间不足'],
  [/cannot open display|failed to connect to (the )?(wayland|x11) display/i, 'displayUnavailable', '无法连接图形会话'],
  [/VK_ERROR_INCOMPATIBLE_DRIVER|failed to create Vulkan instance/i, 'vulkanInitialization', 'Vulkan 初始化失败'],
]

export function processStatus(child, capture, onReason) {
  return new Promise((resolve, reject) => {
    // 固定大小的缓冲只保留最初 4 KiB，其余字节继续排空以免阻塞进程。
    const prefix = Buffer.alloc(4096)
    let used = 0
    const collect = part => { used += part.copy(prefix, used, 0, prefix.length - used) }
    capture?.attach(child)
    child.once('spawn', () => capture?.start(child.pid))
    child.stdout?.on('error', () => child.stdout.resume())
    child.stderr.on('data', collect)
    child.stderr.on('error', () => child.stderr.resume())
    child.once('error', error => {
      // spawn 失败没有子进程退出事件，仍须关闭文件采集器。
      Promise.resolve(capture?.finish(child)).then(() => reject(error), () => reject(error))
    })
    child.once('exit', (code, signal) => {
      const streams = [child.stdout, child.stderr].filter(Boolean)
      // 后代可能继承任一写端；最后一块输出最多延迟 50ms，不等待孤儿永久关闭。
      const timer = setTimeout(finish, 50)
      function finish() {
        clearTimeout(timer)
        for (const stream of streams) {
          stream.off('end', onEnd); stream.resume(); stream.unref?.()
        }
        child.stderr.off('data', collect)
        const status = code ?? signal ?? '?'
        const sample = prefix.toString('utf8', 0, used)
        const [, reason, label] = status !== 0 ? reasons.find(([match]) => match.test(sample)) ?? [] : []
        capture?.exit(code, signal, reason)
        onReason?.(reason)
        // reason 只补充非零状态；一条错误消息不能把正常退出升级为失败。
        const result = reason ? status + ' · ' + label : status
        const pipeEof = capture && { stdout: child.stdout?.readableEnded === true, stderr: child.stderr.readableEnded }
        Promise.resolve(capture?.finish(child, pipeEof)).then(() => resolve(result), () => resolve(result))
      }
      function onEnd() { if (streams.every(stream => stream.readableEnded)) finish() }
      for (const stream of streams) stream.once('end', onEnd)
      onEnd()
    })
  })
}
