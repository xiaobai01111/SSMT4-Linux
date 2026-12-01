import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { registerHooks } from 'node:module'
import test from 'node:test'

const app = new EventEmitter()
const tray = new EventEmitter()
// 仅代替系统窗口和托盘，不代替生产代码中的显示门限。
globalThis.startupSignals = { app, tray }
const electron = `
  export const { app, tray } = globalThis.startupSignals
  export const Menu = { buildFromTemplate: items => items }
  export const dialog = {}, nativeImage = {}
  export class Tray { constructor() { return tray } }
`
const hooks = registerHooks({ resolve(name, context, next) {
  return next(name === 'electron' ? 'data:text/javascript,' + encodeURIComponent(electron) : name, context)
} })
const { bindWindowLifecycle } = await import('../../desktop/window-lifecycle.mjs').finally(() => {
  hooks.deregister()
  delete globalThis.startupSignals
})

function startupWindow(t) {
  // 用虚拟时钟推进等待，不把机器负载或具体等待毫秒数写进契约。
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const window = Object.assign(new EventEmitter(), {
    webContents: Object.assign(new EventEmitter(), { ipc: new EventEmitter() }),
    visible: false, isMinimized: () => false, focus() {},
    show() { this.visible = true }, hide() { this.visible = false },
  })
  // 共享的托盘模拟器需要随窗口释放监听，否则下一次点击会恢复旧窗口。
  Object.assign(tray, { setToolTip() {}, setContextMenu() {}, destroy() { tray.removeAllListeners() } })
  t.after(() => window.emit('closed'))
  const lifecycle = bindWindowLifecycle(window, 'file:///app/index.html', {
    icon: { resize() {} }, isQuitting: () => false,
  })
  // 托盘在页面绘制前就随启动偏好创建。
  lifecycle.apply({ closeToTray: true, language: 'en' })
  return window
}

test('首帧正常到达时立即显示，稍后的载入不会从托盘弹回', t => {
  const window = startupWindow(t)
  // 桌面激活可能早于页面导航；此时即使经过很久，也不能显示空窗口。
  app.emit('activate')
  tray.emit('click')
  t.mock.timers.runAll()
  assert.equal(window.visible, false)
  window.emit('ready-to-show')
  assert.equal(window.visible, true)
  // 首帧允许早于整页装载；后到的装载通知不能覆盖用户关窗的决定。
  window.emit('close', { preventDefault() {} })
  window.webContents.emit('did-finish-load')
  t.mock.timers.runAll()
  assert.equal(window.visible, false)
  tray.emit('click')
  assert.equal(window.visible, true)
})

test('页面载入后没有首帧也能显示，迟来的首帧不会抢回窗口', t => {
  const window = startupWindow(t)
  window.webContents.emit('did-finish-load')
  assert.equal(window.visible, false)
  t.mock.timers.runAll()
  assert.equal(window.visible, true)
  // 模拟用户立刻关闭到托盘，合成器随后才回报首帧。
  window.emit('close', { preventDefault() {} })
  window.emit('ready-to-show')
  assert.equal(window.visible, false)
  app.emit('activate')
  assert.equal(window.visible, true)
})

test('等待首帧时销毁窗口不会再尝试显示', t => {
  const window = startupWindow(t)
  window.webContents.emit('did-finish-load')
  // 关闭到托盘还保留窗口；这里是原生窗口真正销毁，不能再用它。
  window.emit('closed')
  t.mock.timers.runAll()
  assert.equal(window.visible, false)
})
