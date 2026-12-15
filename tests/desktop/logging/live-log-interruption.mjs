import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { PassThrough } from 'node:stream'
import { join } from 'node:path'
import { connectLogChannel } from '../../../electron/transport/log/channel.mjs'
import { resilientLog } from '../../../electron/transport/log/resilient-log.mjs'
import { until } from '../common/desktop-probe-cdp.mjs'

const marker = 'gui_unacknowledged_write'

// 使用独立的临时 HOME，不抢占待测桌面启动时的元数据租约或改变它的历史文件。
export async function exerciseInterruption(env, diskLog) {
  const logs = join(env.HOME, '.SSMT4-Linux', 'logs')
  const event = message => ({ module: 'ui', level: 'WARNING', event: message, message })
  let withhold, crash
  const children = []
  const writer = await resilientLog((retry, onDisconnect) => {
    const child = spawn(env.SSMT4_HOST_BINARY, ['log-writer'], { env, stdio: ['pipe', 'pipe', 'ignore'] })
    const closed = once(child, 'close').then(([code]) => code === 0)
    children.push(closed)
    const input = retry ? child.stdout : new PassThrough()
    if (!retry) {
      // 首次握手和请求正常通过，只截断回执的读端；新连接不经过这个中间管道。
      child.stdout.pipe(input)
      withhold = () => child.stdout.unpipe(input)
      crash = () => child.kill('SIGKILL')
    }
    function abort() { input.destroy(); child.stdin.destroy(); child.kill('SIGKILL') }
    return connectLogChannel({ input, output: child.stdin, closed, abort }, { onDisconnect })
  }, () => {})
  try {
    // 首条成功回执证明握手已完成，不能把握手失败误认成事件交付未知。
    await writer.send(event('gui_start_interruption'))
    withhold()
    const uncertain = assert.rejects(writer.send(event(marker)), { delivery: 'unconfirmed' })
    // 在原始记录已落盘、发送方还没看到回执时，杀掉本次测试的旧写者。
    const old = await until(() => diskLog(logs, marker), '失去回执的实际磁盘记录')
    crash()
    await uncertain
    await assert.rejects(writer.external(event('gui_not_sent')), { delivery: 'notSent' })
    await writer.send(event('gui_during_disconnect'))
    await writer.send(event('gui_after_reconnect'))
    // 入队不是落盘；屏障之后再比较两个会话的原文件与恢复统计。
    await writer.request('flush', {})
    const fresh = await diskLog(logs, 'gui_after_reconnect')
    verifyFiles(old, fresh)
  } finally {
    // 等进程真正退出才允许外层删除测试 HOME，包括被强制终止的旧写者。
    await writer.close()
    await Promise.all(children)
  }
}

function verifyFiles(old, fresh) {
  // 原始正文只能属于旧会话，新会话只能包含统计以及尚未投递的事件。
  assert.notEqual(fresh.name, old.name)
  const matches = (rows, token) => rows.filter(row => row.endsWith(' ' + token)).length
  assert.equal(matches(old.lines, marker), 1)
  assert.equal(matches(fresh.lines, marker), 0, '不能重放旧写者可能已经接收的正文')
  assert.equal(matches(fresh.lines, 'gui_during_disconnect'), 1, '断线期间新收到的页面事件只投递一次')
  assert.equal(matches(fresh.lines, 'gui_after_reconnect'), 1)
  assert.equal(matches(fresh.lines, 'gui_not_sent'), 0)
  assert.ok(fresh.lines.some(row => row.includes('确定未接收 1 条，交付未确认 1 条')), '两种不同的交付结果须可从磁盘区分')
}
