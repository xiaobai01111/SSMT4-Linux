#!/usr/bin/env node
import { spawn } from 'node:child_process'
import { existsSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { openLogChannel } from '../../../../electron/shared/channel.mjs'

const mode = process.env.SSMT4_TEST_SHUTDOWN
// 标记只写入用例私有目录，Rust 根据真实 PID 和就绪状态发送信号。
const mark = (name, value = process.pid) => writeFileSync(name, String(value))
const timer = setInterval(() => {}, 1000)

function server() {
  // 开发服务关闭后留下标记，窗口卸载时可以验证它仍可提供页面资源。
  process.on('SIGTERM', () => {
    mark('server-stopped')
    clearInterval(timer)
  })
  mark('server-pid')
  if (mode !== 'before-port') writeFileSync(process.env.SSMT4_DEV_READY, '41236')
}

function worker() {
  // 正常关闭只应由窗口通知工人。如果宿主提前广播 TERM，这个标记能定位错误。
  process.on('SIGTERM', () => mark('worker-signalled'))
  process.on('message', () => { process.disconnect(); clearInterval(timer) })
  mark('worker-pid')
  return process.send('ready')
}

async function window() {
  if (mode === 'before-hello') {
    // 不消费任何握手字节，模拟 Electron 还未安装 JS 信号处理器时的终止。
    mark('window-ready')
    return
  }
  const logger = await openLogChannel(process.cwd())
  // 使用真实 Node IPC 派生辅助进程，使组长崩溃后的回收路径可测。
  const helper = spawn(process.execPath, [fileURLToPath(import.meta.url), 'worker'], {
    stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
  })
  helper.once('message', () => mark('window-ready'))
  // 与 Electron 一样持续接收信号；退出期间再次收到 TERM 也必须等同一次卸载。
  let closing
  process.on('SIGTERM', () => { closing ??= unload(helper, logger) })
}

async function unload(helper, logger) {
  // 模拟窗口卸载依赖仍然存活的 Nuxt，并在窗口真正退出前等待最后一条日志的回执。
  mark('server-alive-at-unload', !existsSync('server-stopped'))
  try {
    await new Promise((resolve, reject) => helper.send('quit', error => error ? reject(error) : resolve()))
    await logger.send({ level: 'WARNING', module: 'test', event: 'window_unload', message: '页面完成卸载' })
    await logger.close()
  } catch (error) {
    // 宿主若被强杀，已经没有接收回执的一端，窗口仍须回收辅助进程并退出。
    mark('window-error', error.message)
    process.exitCode = 1
  } finally { clearInterval(timer) }
}

if (process.argv[2] === 'worker') worker()
else if (process.argv[1].endsWith('nuxt.mjs')) server()
else await window()
