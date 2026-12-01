import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { registerHooks } from 'node:module'
import test from 'node:test'

async function loadLifecycle(t, native) {
  // 仅拦截系统窗口端口；偏好、托盘重建和对话框仍经过生产分派。
  globalThis.ssmt4LifecycleFixture = native
  t.after(() => { delete globalThis.ssmt4LifecycleFixture })
  const source = 'export const { app, dialog, Menu, nativeImage, Tray } = globalThis.ssmt4LifecycleFixture'
  const hooks = registerHooks({ resolve(name, context, next) {
    return next(name === 'electron' ? 'data:text/javascript,' + encodeURIComponent(source) : name, context)
  } })
  try { return (await import('../../desktop/window-lifecycle.mjs')).bindWindowLifecycle }
  finally { hooks.deregister() }
}

test('已打开的托盘随保存语言更新，退出确认沿用相同语言和默认取消行为', async t => {
  // 系统对话框返回默认按钮，覆盖键盘确认时仍不会退出的路径。
  const menus = [], prompts = []
  const bind = await loadLifecycle(t, {
    app: new EventEmitter(),
    dialog: { showMessageBox(_window, prompt) { prompts.push(prompt); return { response: prompt.defaultId } } },
    Menu: { buildFromTemplate: template => template },
    Tray: class extends EventEmitter {
      setToolTip() {}
      setContextMenu(template) { menus.push(template.filter(item => item.label).map(item => item.label)) }
    },
  })
  // 使用同一个窗口和托盘：只测重建后的标签会漏掉已存在菜单不刷新的回归。
  let hides = 0
  const window = Object.assign(new EventEmitter(), {
    webContents: Object.assign(new EventEmitter(), { ipc: new EventEmitter() }),
    isMinimized: () => false, show() {}, focus() {},
    hide() { hides++ },
  })
  const lifecycle = bind(window, 'file:///app/index.html', {
    icon: { resize() {} }, isQuitting: () => false, quit: () => assert.fail('默认操作不应退出'),
  })
  // 保存偏好和显示对话框走正常调用顺序，不替换窗口内部语言状态。
  for (const language of ['zh-CN', 'en']) {
    lifecycle.apply({ closeToTray: true, confirmExit: true, language })
    await lifecycle.confirmQuit(() => assert.fail('默认操作不应退出'))
  }
  // 菜单为同一个托盘生成两次；完整的新菜单不能残留旧语言按钮。
  assert.deepEqual(menus, [['显示主窗口', '退出应用'], ['Show main window', 'Quit']])
  assert.deepEqual(prompts.map(prompt => [prompt.message, prompt.buttons[prompt.defaultId]]), [
    ['确定退出 SSMT4-Linux 吗？', '取消'], ['Quit SSMT4-Linux?', 'Cancel'],
  ])
  // 隐藏到托盘不弹退出框；发起真正退出时才再次走确认。
  const events = []
  const event = () => ({ preventDefault() { events.push('prevented') } })
  window.emit('close', event())
  assert.equal(hides, 1)
  assert.equal(prompts.length, 2)
  assert.equal(lifecycle.beforeQuit(event()), true)
  await Promise.resolve()
  assert.equal(prompts.length, 3)
  assert.deepEqual(events, ['prevented', 'prevented'])
})
