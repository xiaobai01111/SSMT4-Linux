// 只替换窗口注册表；游戏配置助手、下载 RPC、主进程通道和日志文件全部使用生产实现。
import { writeFileSync } from 'node:fs'
import { bindGameProfiles } from '../../../../electron/library/game-profiles.mjs'
import { downloadCenter } from '../../../../electron/downloads/download-center.mjs'
import { openLogChannel } from '../../../../electron/shared/channel.mjs'
import { bindLogging } from '../../../../electron/shared/ipc.mjs'

const root = process.cwd()
const page = new URL('file:///fixture/index.html')
const handlers = new Map()
const contents = { mainFrame: { url: page.href }, ipc: { handle: (key, fn) => handlers.set(key, fn) } }
const frame = { sender: contents, senderFrame: contents.mainFrame }
const writer = await openLogChannel(root)
const downloads = downloadCenter(root, writer)
try {
  bindLogging(contents, page, writer)
  bindGameProfiles(contents, page, { root, writer })
  downloads.bind(contents, page)
  // 未登记游戏会在真实 Rust 助手内失败，不能在页面预校验时提前拦截。
  const game = await handlers.get('ssmt4:game-profile')(frame, 'launch', 'missing-game')
  const request = handlers.get('ssmt4:downloads')
  const resume = await request(frame, 'resume', '987654321')
  // 同一读取失败连续返回原编号，界面轮询期间不能淹没工人事件。
  const read = await request(frame, 'get', '987654321')
  const repeated = await request(frame, 'get', '987654321')
  writeFileSync(process.env.SSMT4_TEST_BUSINESS, JSON.stringify([game, resume, read, repeated]))
} finally {
  await downloads.shutdown()
  await writer.close()
}
