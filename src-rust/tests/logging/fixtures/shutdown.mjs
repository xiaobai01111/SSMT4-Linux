#!/usr/bin/env node
import { spawn } from 'node:child_process'
import { existsSync, readlinkSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { watchWindowShutdown } from '../../../../electron/transport/launcher.mjs'
import { openLogChannel } from '../../../../electron/transport/log/channel.mjs'

const mode = process.env.SSMT4_TEST_SHUTDOWN
// PID 只能在所属命名空间解释；Rust 在已知宿主的树内找到对应的进程句柄。
const mark = (name, value = `${process.pid} ${readlinkSync('/proc/self/ns/pid')}`) => writeFileSync(name, String(value))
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
  const startup = new AbortController()
  let close = () => { startup.abort(); clearInterval(timer) }
  watchWindowShutdown(() => { mark('window-shutdown-requested'); close() })
  // 模拟宿主突然失联时未隔离的临时窗口仍会收到内核 TERM。
  process.on('SIGTERM', () => { mark('window-signalled'); close() })
  if (mode === 'before-hello') {
    // 先验证关闭套接字能处理尚未开始日志握手的窗口。
    mark('window-ready')
    return
  }
  const logger = await openLogChannel(process.cwd(), { signal: startup.signal }).catch(error => {
    if (!startup.signal.aborted) throw error
  })
  if (!logger || startup.signal.aborted) return
  // 使用真实 Node IPC 派生辅助进程，使组长崩溃后的回收路径可测。
  const helper = spawn(process.execPath, [fileURLToPath(import.meta.url), 'worker'], {
    stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
  })
  helper.once('message', () => mark('window-ready'))
  // 普通关闭必须经专用套接字交给页面处理，等待真实的日志回执。
  let closing
  close = () => { closing ??= unload(helper, logger) }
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
