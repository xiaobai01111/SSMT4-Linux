// 只替换窗口注册表；游戏配置助手、下载 RPC、主进程通道和日志文件全部使用生产实现。
import { writeFileSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { loadPreload } from '../../../../tests/electron/fixtures/coverage-preload.cjs'
import { drainNativeLog } from '../../../../electron/transport/log/native-log.mjs'
import { bindGameProfiles } from '../../../../electron/ipc/library/game-profiles.mjs'
import { bindModManagement } from '../../../../electron/ipc/library/mod-management.mjs'
import { downloadCenter } from '../../../../electron/ipc/downloads/download-center.mjs'
import { openLogChannel } from '../../../../electron/transport/log/channel.mjs'
import { bindLogging } from '../../../../electron/ipc/diagnostics/bindings.mjs'

const root = process.cwd()
const page = new URL('file:///fixture/index.html')
const handlers = new Map()
const contents = { mainFrame: { url: page.href }, ipc: { handle: (key, fn) => handlers.set(key, fn) } }
const frame = { sender: contents, senderFrame: contents.mainFrame }
const writer = await openLogChannel(root)

// 独立 Node 用例没有桌面监督器，由夹具提供同样的真实 Rust 服务和日志管道。
async function standalone() {
  const env = { ...process.env, SSMT4_NATIVE_LOG_PIPE: '1' }
  const child = spawn(env.SSMT4_HOST_BINARY, ['download-center-host'], { env })
  const closed = once(child, 'close')
  // stdout 只读一条就绪帧，stderr 持续排空到独立写者以关联同一轮诊断。
  const logs = drainNativeLog(child.stderr, event => writer.native(event))
  for await (const line of createInterface({ input: child.stdout })) {
    process.env.SSMT4_DOWNLOAD_SOCKET = JSON.parse(line).socket
    return async () => {
      child.stdin.end()
      await Promise.all([closed, logs])
    }
  }
  throw new Error('独立下载宿主没有发出就绪帧')
}

const stop = process.env.SSMT4_DOWNLOAD_SOCKET === undefined ? await standalone() : undefined
const downloads = downloadCenter(true)
try {
  bindLogging(contents, page, writer)
  bindGameProfiles(contents, page, { root, writer })
  bindModManagement(contents, page, { root })
  downloads.bind(contents, page)
  // 未登记游戏会在真实 Rust 助手内失败，不能在页面预校验时提前拦截。
  const game = await handlers.get('ssmt4:game-profile')(frame, 'launch', 'missing-game')
  const request = handlers.get('ssmt4:downloads')
  const resume = await request(frame, 'resume', '987654321')
  // 同一读取失败连续返回原编号，界面轮询期间不能淹没工人事件。
  const read = await request(frame, 'get', '987654321')
  const repeated = await request(frame, 'get', '987654321')
  // 使用实际预加载命令并等待业务回执。没有对应记录时，只有宿主执行撤销才会报告旧目标失效。
  const { renderer, ssmt4Desktop } = loadPreload(new URL('../../../../electron/preload.cjs', import.meta.url))
  renderer.invoke = (channel, ...args) => handlers.get(channel)(frame, ...args)
  const retired = await ssmt4Desktop.modManagement.undeployRetired('missing-game', '9007199254740993', 'dx11')
  writeFileSync(process.env.SSMT4_TEST_BUSINESS, JSON.stringify([game, resume, read, repeated, retired]))
} finally {
  await downloads.shutdown()
  await stop?.()
  await writer.close()
}
