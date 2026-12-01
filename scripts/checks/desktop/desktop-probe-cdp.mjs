import { writeFile } from 'node:fs/promises'
import { setTimeout as delay } from 'node:timers/promises'

// 私有管道不对外开放 DevTools 端口；读端保留跨块的 UTF-8 字符和未结束帧。
export function connectDesktop(child, pipes = child.stdio) {
  const [, , , input, output] = pipes
  const requests = new Map()
  let next = 0, buffer = '', failure
  function fail(error) {
    // 写入回调成功时没有错误；断线后保留第一个原因供之后发出的命令使用。
    if (!error || failure) return
    failure = error
    for (const pending of requests.values()) {
      clearTimeout(pending.timer)
      pending.reject(error)
    }
    requests.clear()
  }
  child.once('error', fail)
  child.once('exit', () => fail(new Error('诊断测试桌面已退出')))
  input.on('error', fail)
  output.on('error', fail)
  // 读端先于进程退出断开时，在途命令也拿不到回执。
  output.once('end', () => fail(new Error('CDP 回执管道已关闭')))
  output.setEncoding('utf8').on('data', text => {
    const frames = (buffer + text).split('\0')
    buffer = frames.pop()
    try {
      for (const line of frames) {
        const msg = JSON.parse(line)
        const pending = requests.get(msg.id)
        // 只消费在途命令的回执，跳过公开事件与超时后的迟到回执。
        if (!pending) continue
        requests.delete(msg.id)
        clearTimeout(pending.timer)
        if (msg.error) pending.reject(new Error(msg.error.message))
        else pending.resolve(msg.result)
      }
    } catch (cause) {
      fail(new Error('无效的 CDP 回执', { cause }))
    }
  })
  return (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    if (failure) return reject(failure)
    const id = ++next
    // 编码可能失败，必须在登记超时与回执处理器之前完成。
    const frame = JSON.stringify({ id, method, params, sessionId }) + '\0'
    const timer = setTimeout(() => {
      const expired = requests.delete(id)
      if (expired) reject(new Error(`CDP 超时: ${method}`))
    }, 20_000)
    requests.set(id, { resolve, reject, timer })
    try {
      // 反压时 Node 会缓冲这一帧；重复发送可能导致输入动作执行两次。
      input.write(frame, fail)
    } catch (cause) {
      fail(cause)
    }
  })
}

// 等待可见效果有独立时限；探测报错立即失败，不能当成页面尚未就绪。
export async function until(probe, description) {
  const deadline = Date.now() + 15_000
  do {
    const result = await probe()
    if (result) return result
    await delay(100)
  } while (Date.now() < deadline)
  throw new Error(`未观察到${description}`)
}

export function pageDriver(cdp, sessionId) {
  // 主页面和查看器共享管道，会话 ID 将命令定向到各自窗口。
  const command = (method, params) => cdp(method, params, sessionId)
  async function run(expression) {
    const reply = await command('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
    if (reply.exceptionDetails) throw new Error(reply.exceptionDetails.exception?.description || reply.exceptionDetails.text)
    return reply.result.value
  }
  async function click(selector) {
    // 脚本只定位真实输入的目标；确认命中位置未被遮挡，不直接触发 DOM 事件。
    const point = await until(() => run(`(() => {
      const node = [...document.querySelectorAll(${JSON.stringify(selector)})].find(node => !node.disabled)
      if (!node) return
      node.scrollIntoView({block:'center',inline:'nearest',behavior:'instant'})
      const r=node.getBoundingClientRect(), x=r.x+r.width/2, y=r.y+r.height/2
      return node.contains(document.elementFromPoint(x,y)) && {x,y}
    })()`), `可点击控件 ${selector}`).catch(async cause => {
      // 若页面已退场，补充上下文也会失败；保留最初的定位失败原因。
      const visible = await run('location.hash + " · " + document.body.innerText.slice(-800)').catch(contextError => {
        throw new AggregateError([cause, contextError], `无法定位 ${selector} 或读取当前测试页面`)
      })
      throw new Error(`找不到 ${selector}，当前测试页面：${visible}`, { cause })
    })
    for (const type of ['mousePressed', 'mouseReleased']) {
      await command('Input.dispatchMouseEvent', { type, ...point, button: 'left', clickCount: 1 })
    }
  }
  async function replaceInput(selector, value) {
    await click(selector)
    // 用真实编辑命令替换字段值，让浏览器和 Vue 处理 input 事件。
    const key = { code: 'KeyA', key: 'a', windowsVirtualKeyCode: 65, modifiers: 2 }
    await command('Input.dispatchKeyEvent', { type: 'keyDown', ...key, commands: ['selectAll'] })
    await command('Input.dispatchKeyEvent', { type: 'keyUp', ...key })
    await command('Input.insertText', { text: String(value) })
  }
  return { run, click, command, replaceInput }
}

// 截图是可选产物，不能代替 DOM 中的验收断言。
export async function capture(page, filename) {
  if (!filename) return
  try {
    const png = await page.command('Page.captureScreenshot', { format: 'png' })
    await writeFile(filename, Buffer.from(png.data, 'base64'))
  } catch (cause) {
    throw new Error(`采集或保存真实窗口截图失败：${filename}`, { cause })
  }
}
