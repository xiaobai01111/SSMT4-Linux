import runtime from '../../../electron/shared/game-runtime-defaults.json' with { type: 'json' }
import { browserStorageTools } from '../../shared/browser-storage/records.mjs'
import { webAddress } from '../../shared/web-address.ts'

export const browserRecords = browserStorageTools(webAddress, runtime)

type Phase = 'start' | 'check' | 'close'
type BrowserReply = { mode?: 'normal' | 'recovery', needsAttention?: true, resourcePending?: true,
  change?: string | null, ok?: true, operationId?: string }
// 只传角色及投影内容；存储键和原始秘密留在 Chromium 档案内。
type StorageChange = { role: string, before: unknown, after: unknown }
type WriteReceipt<T> = { role: string, change: string | null, read: () => unknown, value: T }
interface BrowserStorageBridge {
  readonly request: (action: Phase | 'prepare' | 'finish', payload: unknown) => Promise<BrowserReply | null>
  onClose(handler: (phase: 'check' | 'close') => void): void
}
declare global { interface Window { ssmt4BrowserStorage?: BrowserStorageBridge } }

// 源已落盘但未得到可信代次时携带实际值，调用方可更新界面而不重放保存。
export class BrowserSaveUnprotected<T = unknown> extends Error {
  readonly value: T

  constructor(value: T, cause: unknown) {
    super('BROWSER_STORAGE_SAVE_UNPROTECTED', { cause })
    this.value = value
  }
}

export function browserStorageBridge(writing = false) {
  if (typeof window === 'undefined') return
  // 临时救援窗口没有观测桥，不能因此进入普通网页的持久化后备路径。
  if (writing && window.ssmt4Desktop?.recovery) throw new Error('BROWSER_STORAGE_WRITE_UNAVAILABLE')
  return window.ssmt4BrowserStorage
}

let registered: BrowserStorageBridge | undefined
let started: BrowserStorageBridge | undefined
let closing: BrowserStorageBridge | undefined
let inFlight: Promise<unknown> = Promise.resolve()

// 封存开始后不再排入后台校验，避免重查与退出互相等待。
export function browserStorageClosing() {
  return !!closing && closing === browserStorageBridge()
}

// 页面内排队，桌面的同源窗口之间再由 Web Locks 串行比较和写入。
async function queue<T>(action: () => Promise<T>): Promise<T> {
  const previous = inFlight
  const { promise, resolve } = Promise.withResolvers<void>()
  inFlight = promise
  await previous
  try {
    return await (navigator.locks?.request('ssmt4:browser-storage', action) ?? action())
  } finally {
    // 队列继续处理后续事务；本笔失败仍作为 queue 的拒绝交还给提交者。
    resolve()
  }
}

async function attestOnExit(phase: Exclude<Phase, 'start'>) {
  try {
    await checkBrowserStorage(phase)
  } catch {
    // 不发送空报告。宿主会按超时记未完成；此处仅保留无现场值的诊断标识。
    console.error('BROWSER_STORAGE_ATTESTATION_FAILED', phase)
  }
}

export async function checkBrowserStorage(phase: Phase) {
  const bridge = browserStorageBridge()
  if (!bridge) return
  if (registered !== bridge) {
    bridge.onClose(attestOnExit)
    registered = bridge
  }
  // 关闭先封住新保存，再排队等已经获准写入的操作完成。
  if (phase === 'close') closing = bridge
  return queue(async () => {
    // 使用严格读取而非展示用的默认回退，否则未创建和损坏会被混为一谈。
    const snapshot = await browserRecords.snapshot({ idb: globalThis.indexedDB, local: () => window.localStorage })
    const reply = await bridge.request(phase, snapshot)
    if (!reply?.mode) throw new Error('BROWSER_STORAGE_CHECK_UNAVAILABLE')
    if (phase === 'start' && reply.mode === 'normal') started = bridge
    return { mode: reply.mode, needsAttention: reply.needsAttention, resourcePending: reply.resourcePending }
  })
}

// 启动核对未成功、进入恢复模式或已经关闭时都不能准备新保存。
export function withBrowserStorage<T>(bridge: BrowserStorageBridge, write: () => Promise<T>): Promise<T> {
  if (closing === bridge || started !== bridge) return Promise.reject(new Error('BROWSER_STORAGE_WRITE_UNAVAILABLE'))
  return queue(write)
}

export async function prepareBrowserStorage(bridge: BrowserStorageBridge, change: StorageChange) {
  // null 是合法的无变更回执，缺少字段则代表没有可靠的准备结果。
  const reply = await bridge.request('prepare', change)
  if (!reply || (reply.change !== null && typeof reply.change !== 'string')) throw new Error('BROWSER_STORAGE_PREPARE_FAILED', { cause: reply })
  return reply.change
}

export async function finishBrowserStorage<T>(bridge: BrowserStorageBridge, { role, change, read, value }: WriteReceipt<T>) {
  // 回读发生在源写盘之后；即使读回或确认失败，也不能宣布源未保存。
  try {
    const reply = await bridge.request('finish', { role, change, actual: read() })
    if (!reply?.ok) throw new Error('BROWSER_STORAGE_FINISH_FAILED', { cause: reply })
    return value
  } catch (cause) {
    throw new BrowserSaveUnprotected(value, cause)
  }
}

type LocalWrite<T> = { role: string, key: string, text: string, value: T }

function writeLocal<T>(bridge: BrowserStorageBridge, { role, key, text, value }: LocalWrite<T>) {
  return withBrowserStorage(bridge, async () => {
    const storage = window.localStorage
    const raw = storage.getItem(key)
    const before = browserRecords.projectLocal(role, raw)
    const after = browserRecords.projectLocal(role, text)
    const change = await prepareBrowserStorage(bridge, { role, before, after })
    // 防止绕过写者的外部修改在等待 prepare 回执期间被旧值覆盖。
    if (storage.getItem(key) !== raw) throw new Error('BROWSER_STORAGE_CHANGED')
    storage.setItem(key, text)
    return finishBrowserStorage(bridge, { role, change, read: () => browserRecords.readLocal(role, storage), value })
  })
}

// 网页预览没有桌面握手，沿用原有草稿键和同步 localStorage 写法。
export function writeDraftStorage(key: string, text: string) {
  const bridge = browserStorageBridge(true)
  if (!bridge) return localStorage.setItem(key, text)
  const role = browserRecords.localRole(key)
  if (!role?.startsWith('draft:')) throw new Error('BROWSER_STORAGE_INVALID')
  return writeLocal(bridge, { role, key, text, value: undefined })
}

export function writeModPreferenceStorage<T>(key: string, text: string, value: T) {
  const bridge = browserStorageBridge(true)
  if (bridge) return writeLocal(bridge, { role: 'mod-preferences', key, text, value })
  window.localStorage.setItem(key, text)
  return value
}
