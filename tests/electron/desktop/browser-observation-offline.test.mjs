import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { checkBrowserStorage, desktopModPreferences, writeDraftStorage } from '../../../src/features/storage/browser.ts'
import preload from '../fixtures/coverage-preload.cjs'
import { startMain } from '../fixtures/main-startup.mjs'

test('恢复库不可用时仍能保存至原档案，关闭主窗口会退出应用', { timeout: 5000 }, async t => {
  // 模拟恢复索引失联而非档案隔离，原路径和个人数据仍可用。
  const { run, hello, calls } = await startMain(t, { observeBrowser: false, reason: '恢复库不可用' })
  assert.equal(run.paths.get('sessionData'), hello.profile)
  run.ready.resolve()
  const window = await run.loaded.promise
  const entry = new URL('../../../electron/preload.cjs', import.meta.url)
  // 执行窗口实际选择的 preload 参数；未注册的 IPC 若被调用，夹具会直接拒绝。
  const bridge = preload.loadPreload(entry, window.options.webPreferences.additionalArguments)
  bridge.renderer.invoke = async (channel, ...args) => window.invoke(channel.slice('ssmt4:'.length), ...args)
  assert.equal(bridge.ssmt4Desktop.recovery, false)
  assert.equal(bridge.ssmt4Desktop.startupIssue, true)
  assert.equal(window.handlers.has('ssmt4:browser-storage'), false)
  // 单次业务校验不能证明报告之外的启动失败已恢复。
  const { value } = await window.invoke('metadata', 'check')
  assert.equal(value.mode, 'normal')
  assert.equal(value.items.some(row => row.id === 'startup'), false)
  assert.equal(value.startupNotices.find(row => row.id === 'startup')?.reason, '恢复库不可用')

  const draft = new Map()
  const localStorage = { setItem: (key, value) => draft.set(key, value) }
  // 仅替换浏览器 API，收尾恢复原进程；业务草稿仍用正式写者。
  for (const [key, value] of Object.entries({ window: bridge, localStorage })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key)
    Object.defineProperty(globalThis, key, { value, configurable: true })
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : Reflect.deleteProperty(globalThis, key))
  }
  assert.equal(await checkBrowserStorage('start'), undefined)
  const key = 'ssmt4.game-settings.v1:game:demo'
  const text = '{"info":{"displayName":"Demo"}}'
  await writeDraftStorage(key, text)
  assert.equal(draft.get(key), text)
  // 只有界面草稿可写。缺少正式资料桥时，不能把旧副本当成当前偏好。
  await assert.rejects(desktopModPreferences(), /BROWSER_STORAGE_WRITE_UNAVAILABLE/)
  // 原生偏好走另一个 IPC，停用观测桥不能阻止它交付写入。
  await bridge.ssmt4Preferences.set('theme', 'light')
  assert.match(await readFile(calls, 'utf8'), /^ui-preferences theme light$/m)
  window.requestClose()
  assert.equal(await run.exited.promise, 0)
})
