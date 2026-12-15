import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { accessPreferences, defaults, type Preferences } from '../../../src/desktop/preferences.ts'

type PreferenceLock = { request(name: string, operation: () => Preferences | null): Promise<Preferences | null> }

function browserStorage(t: TestContext, values: Record<string, string> = {}, locks?: PreferenceLock) {
  // 记录写入后的原值，便于区分纯读取与意外写回缺省值。
  const entries = new Map(Object.entries(values))
  const localStorage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> = {
    getItem: key => entries.get(key) ?? null,
    setItem: (key, value) => entries.set(key, value),
    removeItem: key => entries.delete(key),
  }
  // Node 自带的 navigator 可能含系统锁管理器；用受控浏览器边界复现两个标签的时序。
  const navigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')
  Object.defineProperty(globalThis, 'navigator', { value: { locks }, configurable: true })
  t.after(() => {
    if (navigator) Object.defineProperty(globalThis, 'navigator', navigator)
    else Reflect.deleteProperty(globalThis, 'navigator')
  })
  Object.assign(globalThis, { window: { localStorage } })
  t.after(() => { Reflect.deleteProperty(globalThis, 'window') })
  return entries
}

test('重置外观不覆盖旧版主题与语言；无法执行桌面动作时不写浏览器设置', async t => {
  const entries = browserStorage(t, { 'ssmt4.theme': 'system', 'ssmt4.language': 'en' })
  assert.equal(await accessPreferences(['closeToTray', true]), null)
  assert.equal(await accessPreferences(['includePrereleases', true]), null)
  // 老版主题与语言保留各自的键；外观只能写入单独的完整快照。
  assert.equal((await accessPreferences(['contentBlur', 15]))?.appearance.contentBlur, 15)
  const persisted = JSON.parse(entries.get('ssmt4.appearance')!)
  assert.equal(persisted.contentBlur, 15)
  assert.equal((await accessPreferences(['theme', 'light']))?.theme, 'light')
  // 只有外观键应删除；主题和语言必须仍可供旧版本读取。
  const reset = await accessPreferences(['appearance', 'default'])
  assert.deepEqual(reset, { ...defaults, theme: 'light', language: 'en' })
  assert.equal(reset.includePrereleases, false)
  assert.deepEqual([...entries], [['ssmt4.theme', 'light'], ['ssmt4.language', 'en']])
})

test('偏好写入在拿到同源锁后重新读取，保留另一个窗口刚保存的字段', async t => {
  const queue = Promise.withResolvers<void>()
  const requests: string[] = []
  const entries = browserStorage(t, {}, { request: (name, operation) => { requests.push(name); return queue.promise.then(operation) } })
  const save = accessPreferences(['titlebarHeight', 56])
  // 当前窗口还在等待锁；另一标签的写已经提交，不能在获得锁后仍沿用旧快照。
  assert.deepEqual(requests, ['ssmt4.preferences'])
  const otherWindow = JSON.stringify({ contentBlur: 12 })
  entries.set('ssmt4.appearance', otherWindow)
  queue.resolve()
  assert.deepEqual((await save)?.appearance, { ...defaults.appearance, contentBlur: 12, titlebarHeight: 56 })
  const persisted = JSON.parse(entries.get('ssmt4.appearance')!)
  assert.equal(persisted.contentBlur, 12)
})

test('损坏的外观与桌面读取失败均不写入浏览器默认值', async t => {
  const entries = browserStorage(t, { 'ssmt4.appearance': '{损坏', 'ssmt4.language': 'en' })
  // 切到桌面桥后保持同一个本地存储，捕捉意外回退的读写。
  assert.deepEqual(await accessPreferences(), { ...defaults, language: 'en' })
  // 损坏值仍可诊断。桌面拒绝时也不能用浏览器中的值冒充真实配置。
  const corrupt = entries.get('ssmt4.appearance')
  assert.equal(corrupt, '{损坏')
  const failure = { error: '磁盘无权限', operationId: '1-2' }
  const ssmt4Preferences: Partial<Window['ssmt4Preferences']> = { read: async () => failure, set: async () => null }
  Object.assign(window, { ssmt4Preferences })
  await assert.rejects(accessPreferences(), error => error === failure)
  assert.equal(await accessPreferences(['language', 'zh-CN']), null)
  const language = entries.get('ssmt4.language')
  assert.equal(language, 'en')
})
