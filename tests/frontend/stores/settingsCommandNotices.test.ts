import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test, { type TestContext } from 'node:test'
import { createPinia } from 'pinia'
import type { IpcFailure, StorageSnapshot } from '../../../src/desktop/bridge.ts'
import type { Preferences } from '../../../src/desktop/preferences.ts'

// 保留真实的设置队列、回执与本地化；Node 不加载 Nuxt 别名或 Element Plus 界面。
import { uiText } from '../../../src/shared/uiText.ts'

const moduleWith = (source: string) => ({ url: 'data:text/javascript,' + encodeURIComponent(source), shortCircuit: true })
const hooks = registerHooks({ resolve(name, context, next) {
  if (name === '@/features/feedback/notifications') return moduleWith('export const showNotification = (...notice) => window.notices.push(notice)')
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
// 依赖载入完成后立即撤销别名规则，不影响本文件后续载入的模块。
const { usePreferencesStore } = await import('../../../src/stores/preferences.ts')
const { useStorageStore } = await import('../../../src/stores/storage/locations.ts')
const { defaults } = await import('../../../src/desktop/preferences.ts')
hooks.deregister()

const diagnostic = 'f2a053db-0c7b-4154-ae30-3d9d8a6f0832'
const suffix = ` [诊断 ${diagnostic}]`

// 直接沿用桌面桥的回执类型，每个场景只提供实际使用的入口。
type StorageBridge = Pick<NonNullable<Window['ssmt4Desktop']>, 'storage'>
interface WindowBridges {
  ssmt4Preferences: Partial<NonNullable<Window['ssmt4Preferences']>>
  ssmt4Desktop?: StorageBridge
}

function renderer(t: TestContext, bridges: WindowBridges) {
  // 每个场景有独立窗口与 Pinia 实例，通知数量不能依赖前一个用例。
  const notices: string[][] = []
  Object.assign(globalThis, { window: { ...bridges, notices } })
  t.after(() => { Reflect.deleteProperty(globalThis, 'window') })
  return { pinia: createPinia(), notices }
}

test('偏好读取失败保持内联，保存拒绝仅通知并回退', async t => {
  // 挂起保存以观察宿主拒绝前的乐观选择，而不是只验证最终值。
  const save = Promise.withResolvers<IpcFailure>()
  let current: Preferences | null = null
  const { pinia, notices } = renderer(t, { ssmt4Preferences: {
    read: async () => current,
    set: async (...[key]) => key === 'language' ? save.promise : null,
  } })
  const prefs = usePreferencesStore(pinia)
  await prefs.update()
  assert.equal(uiText(prefs.values.language, prefs.readError), '无法读取已保存的界面设置。')
  assert.deepEqual(notices, [])

  // 使用已确认的英文设置，失败的语言切换不能改变其自身通知的语言。
  current = { ...defaults, language: 'en' }
  await prefs.update()
  assert.equal(prefs.readError, '')
  const failed = prefs.update(['language', 'zh-CN'])
  assert.equal(prefs.values.language, 'zh-CN')
  save.resolve({ error: '保存界面偏好失败。', operationId: diagnostic })
  await failed
  assert.equal(prefs.values.language, 'en')
  assert.equal(prefs.readError, '')
  // Electron 拒绝请求也必须回滚，不得无提示地丢掉设置。
  await prefs.update(['theme', 'light'])
  assert.equal(prefs.values.theme, defaults.theme)
  assert.equal(prefs.readError, '')
  const rollback = 'Couldn’t save your change. Your previous selection has been restored.'
  assert.deepEqual(notices, [['error', 'Settings', rollback + suffix], ['error', 'Settings', rollback]])
})

test('目录命令保留可用快照，通知失败而不覆盖迁移警告', async t => {
  const active = { data: '/old', config: '/old/config', logs: '/old/logs' }
  // 旧迁移警告带路径和诊断号，即使本次命令失败也要保留。
  const migrationError = 'destination is not empty: /new' + suffix
  const planned = { active, next: { ...active, data: '/new' }, overrides: { data: '/new', config: null }, pending: true, error: migrationError,
    errorCode: 'STORAGE_DESTINATION_NOT_EMPTY', errorParams: { path: '/new' } }
  let state: StorageSnapshot = planned
  let result: Awaited<ReturnType<StorageBridge['storage']>> = { state }
  const { pinia, notices } = renderer(t, {
    ssmt4Preferences: { read: async () => ({ ...defaults, language: 'en' }) },
    ssmt4Desktop: { storage: async () => result },
  })
  await usePreferencesStore(pinia).update()
  const storage = useStorageStore(pinia)
  await storage.run('read')
  await storage.run('choose', 'data')
  const warning = 'The destination folder is not empty · /new' + suffix
  assert.equal(storage.readError, warning)
  // 选择器取消只返回现有快照；上次启动的问题不应变成本次命令的通知。
  assert.deepEqual(notices, [])

  // 回执可以带可用的新状态和独立的写操作拒绝，两部分都不能吞掉。
  state = { ...state, next: { ...active, data: '/new', config: '/new/config' } }
  result = { state, error: 'select an owned directory', errorCode: 'STORAGE_CHOOSE_OWNED_EMPTY_DIRECTORY', operationId: diagnostic }
  await storage.run('reset', 'config')
  assert.deepEqual(storage.snapshot, state)
  assert.equal(storage.readFailure, '')
  assert.equal(storage.readError, warning)
  // 独立字段使用当前语言，只有上方的旧格式警告保留原始中文后缀。
  const localized = ` [Diagnostic ${diagnostic}]`
  const refused = ['error', 'Storage locations', 'Choose an empty folder that you own.' + localized]
  assert.deepEqual(notices, [refused])

  // 空回执既可来自命令拒绝也可来自读取；只有前者应该弹通知。
  result = null
  await storage.run('restart')
  assert.equal(storage.readError, warning)
  assert.deepEqual(notices, [refused, ['error', 'Storage locations', 'Couldn’t access the storage settings.']])
  await storage.run('read')
  assert.equal(storage.readError, 'Couldn’t access the storage settings.')
  assert.deepEqual(storage.snapshot, state)
  // 成功重读清除临时读取失败，不会抹掉宿主仍保留的迁移警告。
  result = { state }
  await storage.run('read')
  assert.equal(storage.readError, warning)
  assert.equal(notices.length, 2)
  const reason = 'I/O error: /original/copy $&'
  result = { state: { ...state, error: reason, errorCode: 'STORAGE_ARCHIVE_INCOMPLETE', errorParams: { reason }, operationId: diagnostic } }
  await storage.run('read')
  assert.equal(storage.readError, 'Storage moved, but the original folders could not all be archived · ' + reason + localized)

  const raw = 'File error：/mount/name $&'
  result = { state: { ...state, error: raw, errorCode: 'OS_EIO', operationId: diagnostic } }
  await storage.run('read')
  assert.equal(storage.readError, raw + localized)
})
