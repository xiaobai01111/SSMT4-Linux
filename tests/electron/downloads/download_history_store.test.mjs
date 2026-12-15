import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { createPinia } from 'pinia'
import { watch } from 'vue'

// Node 不加载 Nuxt 路径别名或通知组件；用可记录的通知出口观察真实 Pinia 账本。
const translationModule = JSON.stringify(new URL('../../../src/shared/translate.ts', import.meta.url).href)
const ports = {
  '@/composables/useUiText': `import { translate } from ${translationModule};
    export const useUiText = () => (key, params) => translate('en', key, params)`,
  '@/features/feedback/notifications': `export function showNotification(...args) {
      window.notices.push(args); return { close: () => window.dismissed.push(args) }
    }
    export const showProgressNotification = title => { window.openCards.add(title); return { close: () => window.openCards.delete(title) } }`,
}
const hooks = registerHooks({ resolve(name, context, next) {
  if (Object.hasOwn(ports, name)) return { url: 'data:text/javascript,' + encodeURIComponent(ports[name]), shortCircuit: true }
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
// 仅拦截产品模块的加载，Pinia、Vue 和之后的测试仍走 Node 的常规解析。
const { useVersionJobsStore } = await import('../../../src/stores/downloads/versionJobs.ts').finally(() => hooks.deregister())

const job = (jobId, phase) => ({ jobId, phase, kind: 'dxvk', name: jobId, releaseId: jobId, error: null })
const gameJob = (jobId, phase) => ({ jobId, phase, kind: 'game', name: jobId, gameId: 'fixture', error: null })
// 默认值对应首次迁移后的世代，尾游标仍使用任务号而不是世代号。
const page = (items, historyRevision = '0', nextCursor = null) => ({ value: { items, historyRevision, nextCursor } })
const ids = jobs => jobs.map(item => item.jobId)

function idle(store) {
  // restore 和命令结束都会自行发起查询；等待操作结束而不是依赖固定的测试时延。
  if (!store.loading) return Promise.resolve()
  return new Promise(resolve => {
    const stop = watch(() => store.loading, busy => { if (!busy) { stop(); resolve() } })
  })
}

async function opened(t, bridge) {
  // 每次恢复拥有独立的桌面桥和卡片集合，防止上一个窗口的定时器或状态参与断言。
  const browser = Object.assign(new EventTarget(), { ssmt4Desktop: { downloads: bridge }, notices: [], dismissed: [], openCards: new Set(), setTimeout })
  globalThis.window = browser
  let store
  // stop 会关闭卡片并移除焦点监听，必须在还持有测试窗口时执行。
  t.after(() => {
    try {
      store?.stop()
    } finally {
      delete globalThis.window
    }
  })
  store = useVersionJobsStore(createPinia())
  store.restore()
  await idle(store)
  return store
}

test('本窗口清空覆盖在途旧页，保留活动卡片、计数及清空后才结算的旧任务', async t => {
  const active = job('1', 'downloading'), finished = job('8', 'complete')
  const stale = Promise.withResolvers()
  let cleared = false, settled = false
  const store = await opened(t, {
    list(scope, cursor) {
      if (scope === 'active') return page(settled ? [] : [active])
      // 只阻塞尾页，让清空后的首屏能在旧分页抵达之前返回。
      if (cursor) return stale.promise
      return cleared ? page([], '1') : page([finished], '0', '8')
    },
    clearHistory() { cleared = true; return { value: null } },
    get() { return { value: job('1', 'complete') } },
  })
  // 历史尾页的 IPC 未返回也能确认清空，清空的是宿主全集而非已加载的 ID。
  const older = store.loadMore()
  assert.equal(await store.clearHistory(), true)
  assert.deepEqual(ids(store.active), ['1'])
  // 结果页虽已清空，原任务的进度反馈仍应持有同一个未关闭的卡片。
  assert.equal(window.openCards.size, 1)
  assert.equal(store.completed.dxvk, 1)
  assert.equal(store.historyCursor, null)
  // 旧分页含首屏未加载的行，晚于清空抵达也不能重新填入历史。
  stale.resolve(page([job('6', 'failed')]))
  await older
  await idle(store)
  assert.deepEqual(ids(store.history), [])
  settled = true
  await store.refresh()
  assert.deepEqual(ids(store.history), ['1'])
  assert.equal(store.completed.dxvk, 2)
  assert.equal(window.openCards.size, 0)
})

test('其它窗口清空时放弃旧游标，从新首屏重新开始；隐藏回执只结算一次', async t => {
  // 这两个世代转成 Number 会相等；误判为同一代会继续沿用游标 9。
  const first = '9007199254740992', next = '9007199254740993'
  let remote = false
  const hidden = { ...gameJob('1', 'complete'), historyCleared: true }
  const store = await opened(t, {
    list(scope, cursor) {
      if (scope === 'active') return page(remote ? [] : [gameJob('1', 'paused')])
      if (!remote) return page([job('9', 'failed')], first, '9')
      // 原游标在新历史的尾部之外，不能拿这个空尾页充当新首屏。
      return cursor ? page([], next) : page([job('12', 'cancelled')], next, '12')
    },
    // 同一个已隐藏的终态既可由查询补发，也可由重复入队交付。
    get: () => ({ value: hidden }), enqueueGame: () => ({ value: hidden }),
  })
  remote = true
  await store.loadMore()
  assert.deepEqual(ids(store.history), ['12'])
  assert.equal(store.historyCursor, '12')
  assert.equal(store.completed.game, 1)
  assert.equal(window.notices.length, 1)
  // 重复入队得到的不是新任务，不能重复发结果通知、增加完成次数或打开历史。
  assert.deepEqual(await store.enqueueGame('fixture', '', ''), hidden)
  await idle(store)
  assert.deepEqual(ids(store.history), ['12'])
  assert.equal(store.completed.game, 1)
  assert.equal(window.notices.length, 1)
})

test('清空失败只通知一次，保留历史与游标，排队的控制随后执行', async t => {
  const control = Promise.withResolvers(), clear = Promise.withResolvers()
  const operationId = '1a785a01-0123-4abc-8def-000000000001'
  const calls = []
  const store = await opened(t, {
    list: scope => scope === 'active' ? page([job('1', 'paused')]) : page([job('2', 'complete')], '0', '2'),
    pause() { calls.push('pause'); return control.promise },
    // 两个独立的可控回执分别卡住写操作两端，不依赖调度器碰巧按测试顺序运行。
    clearHistory() { calls.push('clear'); return clear.promise },
    resume() { calls.push('resume'); return { value: job('1', 'downloading') } },
  })
  const pausing = store.control('pause', '1')
  assert.equal(store.canClearHistory, false)
  assert.equal(await store.clearHistory(), false)
  control.resolve({ value: job('1', 'paused') })
  await pausing
  const clearing = store.clearHistory()
  const resuming = store.control('resume', '1')
  assert.equal(store.clearingHistory, true)
  assert.equal(await store.clearHistory(), false)
  assert.deepEqual(calls, ['pause', 'clear'])
  clear.resolve({ error: 'download.title', operationId })
  assert.equal(await clearing, false)
  await resuming
  await idle(store)
  // 清空失败不进入读取故障栏，后续控制和轮询也不能重复通知。
  assert.deepEqual(calls, ['pause', 'clear', 'resume'])
  assert.deepEqual(ids(store.history), ['2'])
  assert.equal(store.historyCursor, '2')
  assert.deepEqual(window.notices, [['error', 'Clear all history', `download.title [诊断 ${operationId}]`]])
  assert.equal(store.canClearHistory, true)
})

test('安装器确认被拒时只通知一次，保留等待任务；列表读取失败仍可重试', async t => {
  const confirmation = Promise.withResolvers()
  const waiting = gameJob('1', 'awaiting_installer')
  const operationId = '1a785a01-0123-4abc-8def-000000000002'
  let readError = false, sent = 0
  const store = await opened(t, {
    list: scope => readError ? { error: '读取失败', operationId } : page(scope === 'active' ? [waiting] : []),
    confirmInstaller() { sent++; return confirmation.promise },
  })
  const command = store.confirmInstaller('1', 'runtime')
  assert.equal(store.pending.has('1'), true)
  assert.equal(store.confirmInstaller('1', 'runtime'), undefined)
  assert.equal(sent, 1)
  confirmation.resolve({ error: '所选本地 Proton 不可用，请重新选择', errorCode: 'DOWNLOAD_RUNTIME_UNAVAILABLE', operationId })
  assert.equal(await command, undefined)
  await idle(store)
  assert.equal(store.pending.has('1'), false)
  assert.deepEqual(store.active, [waiting])

  readError = true
  await store.refresh()
  const [commandFailure, readFailure] = window.notices
  assert.deepEqual(commandFailure, ['error', 'Downloads', `The selected local Proton runtime is unavailable. Choose another runtime. [诊断 ${operationId}]`])
  // 命令失败即结束；读取失败的通知保留原句柄供原地重试。
  assert.deepEqual(readFailure.slice(0, 2), ['error', 'Downloads'])
  assert.equal(readFailure[2].text, `读取失败 [诊断 ${operationId}]`)
  assert.equal(readFailure[2].action.label, 'Retry')
  await readFailure[2].action.run()
  assert.equal(window.notices.length, 2)
  assert.deepEqual(window.dismissed, [])
  readError = false
  await readFailure[2].action.run()
  assert.deepEqual(window.dismissed, [readFailure])
  assert.deepEqual(store.active, [waiting])
})

test('失败任务的离页通知可按宿主持久任务号检索，轮询不重复通知', async t => {
  const failed = { ...job('1', 'failed'), error: '解压失败' }
  let settled = false
  const store = await opened(t, {
    list(scope) {
      // 模拟结算后的两份独立数据：活动页移除任务，历史页持续保留宿主回执。
      if (scope === 'active') return page(settled ? [] : [job('1', 'downloading')])
      return page(settled ? [failed] : [])
    },
  })
  settled = true
  await store.refresh()
  await store.refresh()
  assert.deepEqual(window.notices, [['error', 'DXVK · 1', 'Installation failed · 解压失败 · Task #1']])
})

test('先结算后迟到的命令仍通知，不在新版首屏与 get 对账前恢复展示行', async t => {
  const late = Promise.withResolvers(), head = Promise.withResolvers()
  const receipt = gameJob('1', 'complete')
  let remote = false
  const store = await opened(t, {
    list(scope) {
      if (scope === 'active') return page([])
      return remote ? head.promise : page([job('9', 'failed')])
    },
    enqueueGame: () => late.promise,
    get: () => ({ value: { ...receipt, historyCleared: true } }),
  })
  const submitting = store.enqueueGame('fixture', '', '')
  // 宿主在两个窗口间先结算、再清空；此窗口直到请求完成都没看见新世代。
  remote = true
  late.resolve({ value: receipt })
  await submitting
  assert.deepEqual(ids(store.history), ['9'])
  assert.equal(window.notices.length, 1)
  // 首屏没有列出的低 ID 由 get 裁定；该回执标注隐藏也不会再次发送通知。
  head.resolve(page([], '1'))
  await idle(store)
  assert.deepEqual(store.history, [])
  assert.equal(store.completed.game, 1)
})

test('只通知新观察到的安装器确认和网络暂停，继续后再次断网可重新通知', async t => {
  const reason = '版本信息：连接超时（已重试 1 次），已暂停'
  const awaiting = { ...gameJob('1', 'awaiting_installer'), actions: ['reviewInstaller', 'cancel'] }
  const installer = ['info', 'Game · 1', 'Open Downloads to confirm running the installer.']
  const warning = ['warning', 'DXVK · 2', { text: `Download paused: ${reason}`, logKey: 'download.job.networkPausedNotice' }]
  const manual = job('2', 'paused'), queued = job('2', 'queued')
  const network = { ...manual, error: reason }
  // 保留一批宿主重启前就在等待的任务，确保首次快照只建立基线。
  const game = gameJob('1', 'extracting')
  const restored = [{ ...gameJob('3', 'awaiting_installer'), actions: ['reviewInstaller'] }, { ...job('4', 'paused'), error: reason }]
  let active = [game, job('2', 'downloading'), ...restored]
  let history = [job('5', 'failed')]
  const stale = Promise.withResolvers()
  let nextActive
  const store = await opened(t, {
    list(scope) {
      if (scope !== 'active') return page(history)
      // 只替换一次活动回执，随后由当前宿主状态接管，不让旧 Promise 干扰后续轮询。
      const response = nextActive ?? page(active)
      nextActive = undefined
      return response
    },
    pause: () => ({ value: manual }),
    resume: () => ({ value: queued }),
  })
  assert.deepEqual(window.notices, [])

  // 控制使飞行中的快照无效；旧快照里的两项以及手动暂停均不得弹出通知。
  nextActive = stale.promise
  const refreshing = store.refresh()
  active = [game, manual, ...restored]
  await store.control('pause', '2')
  stale.resolve(page([awaiting, network, ...restored]))
  await refreshing
  await idle(store)
  assert.deepEqual(window.notices, [])

  // 第一次进入等待时两类通知各一次；再次断网只重复网络通知。
  for (const notices of [[installer, warning], [installer, warning, warning]]) {
    active = [active[0], queued, ...restored]
    await store.control('resume', '2')
    await idle(store)
    active = [awaiting, network, ...restored]
    // 重复读取同一状态不应重复通知。
    await store.refresh()
    await store.refresh()
    assert.deepEqual(window.notices, notices)
  }
  assert.deepEqual(ids(store.active), ['1', '2', '3', '4'])
  assert.equal(window.openCards.has('Game · 1'), true)

  // 同一轮活动快照可能早于历史结算；终态照常通知一次并关闭进度卡片。
  history = [history[0], gameJob('1', 'cancelled')]
  await store.refresh()
  await store.refresh()
  assert.deepEqual(window.notices, [installer, warning, warning, ['info', 'Game · 1', 'Canceled']])
  assert.deepEqual(ids(store.active), ['2', '3', '4'])
  assert.deepEqual(ids(store.history), ['5', '1'])
  assert.equal(window.openCards.has('Game · 1'), false)
})

test('3DMigoto 任务离开设置页后可继续操作，只按来源和版本去重并公告结算', async t => {
  const source = 'xxmi-libs', version = 'v1+rc.2', releaseId = `${source}:${version}`
  const queued = { ...job('1', 'queued'), kind: 'migoto', releaseId, name: `XXMI ${version}` }
  // 让宿主回执保持在途，覆盖活动列表还看不到任务时的重复提交。
  const receipt = Promise.withResolvers()
  const calls = []
  let current
  const store = await opened(t, {
    list(scope) {
      if (!current) return page([])
      return page((current.phase === 'complete') === (scope === 'history') ? [current] : [])
    },
    enqueueLoaderRelease(...args) { calls.push(args); return current ? { value: current } : receipt.promise },
    pause() { current = { ...queued, phase: 'paused' }; return { value: current } },
    resume() { current = queued; return { value: current } },
  })
  const submitting = store.enqueueLoaderRelease(source, version)
  assert.equal(store.isSubmitted('migoto', releaseId), true)
  assert.equal(store.enqueueLoaderRelease(source, version), undefined)
  current = queued
  receipt.resolve({ value: queued })
  assert.deepEqual(await submitting, queued)
  await idle(store)
  assert.equal(store.isSubmitted('migoto', releaseId), true)
  // 不同清单可以有同名版本，不能按版本号全局去重。
  assert.equal(store.isSubmitted('migoto', `wwmi:${version}`), false)
  assert.equal(store.enqueueLoaderRelease(source, version), undefined)
  assert.deepEqual(calls, [[source, version]])
  assert.equal(window.openCards.has(`3DMigoto · XXMI ${version}`), true)

  // 下载中心并未挂载，窗口仍可控制同一个任务并在历史中对账。
  assert.equal((await store.control('pause', '1')).phase, 'paused')
  await idle(store)
  assert.equal((await store.control('resume', '1')).phase, 'queued')
  await idle(store)
  current = { ...queued, phase: 'complete' }
  await store.refresh()
  assert.deepEqual(store.active, [])
  assert.deepEqual(store.history, [current])
  assert.equal(store.isSubmitted('migoto', releaseId), false)
  assert.equal(store.completed.migoto, 1)
  assert.equal(window.openCards.size, 0)
  assert.deepEqual(window.notices, [['success', `3DMigoto · XXMI ${version}`, 'Download complete']])

  // 宿主对已缓存版本可返回相同终态，不增加完成计数或再次通知。
  assert.deepEqual(await store.enqueueLoaderRelease(source, version), current)
  await idle(store)
  assert.equal(store.completed.migoto, 1)
  assert.equal(window.notices.length, 1)
})
