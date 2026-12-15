import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { translate } from '../../../src/shared/translate.ts'
import { handledFailure } from '../../../src/diagnostics/operations.ts'
import { gameErrorKey } from '../../../src/features/games/error.ts'
import { uiText } from '../../../src/shared/uiText.ts'

// 保留真实维护模块与回执解析；只替换对 DOM 的通知出口。
const hooks = registerHooks({ resolve(name, context, next) {
  if (name === '@/features/feedback/notifications') {
    const port = 'export const showNotification = (...args) => window.notices.push(args)'
    return { url: 'data:text/javascript,' + encodeURIComponent(port), shortCircuit: true }
  }
  if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
  return next(name, context)
} })
const {
  gameMaintenanceSample, gameMaintenanceState, readGameInstallStatus, showGameMaintenanceResult, startGameMaintenance,
  startGameDirectoryUpdate,
} = await import('../../../src/features/games/maintenance.ts')
// 别名仅在导入被测模块期间解析，避免改变其他测试的加载行为。
hooks.deregister()

// 安装号超过 JavaScript 的整数精度，匹配时不能把它转成数值。
const gameId = 'test-game', jobId = '9007199254740993'
const request = action => ({ gameId, jobId, action, gameName: 'Test Game' })
const report = (action, phase = 'running', fields = {}) => ({ jobId, action, phase, verifiedFiles: null, error: null, ...fields })
const reply = value => Promise.resolve({ value })
const status = (item, installation = jobId) => reply({ gameId, maintenance: item, installed: installation ? { jobId: installation } : null })
const options = { unavailable: 'command failed', t: (key, params) => translate('zh-CN', key, params) }

function renderer(t, gameStatus) {
  // 测试自行推进轮询时钟，不靠真实等待或改变生产间隔。
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const browser = {
    ssmt4Desktop: { downloads: { gameStatus } }, notices: [], ssmt4Logging: { write: async () => {} },
    setTimeout: (...args) => setTimeout(...args),
  }
  globalThis.window = browser
  t.after(() => { delete globalThis.window })
  return browser.notices
}

test('受理回执不报成功；在途读共享，没有前台读取时真实卸载终态只通知一次', async t => {
  let polls = 0
  const first = Promise.withResolvers(), accepted = Promise.withResolvers()
  const notices = renderer(t, id => {
    assert.equal(id, gameId)
    return ++polls === 1 ? first.promise : status(report('uninstall', 'complete'), null)
  })
  // 受理前占位也必须互斥，否则第二次点击可抢占原任务。
  const submit = startGameMaintenance(request('uninstall'), () => accepted.promise, options)
  assert.equal(polls, 0)
  await startGameMaintenance(request('verify'), () => assert.fail('另一个动作覆盖了正在受理的操作'), options)
  // 受理应开启状态查询，但不能替代宿主确认的终态。
  accepted.resolve({ value: report('uninstall') })
  await submit
  const joined = gameMaintenanceState.get(gameId)()
  assert.equal(polls, 1)
  // 前台加入在途请求，第一次返回仍是运行态。
  first.resolve(await status(report('uninstall')))
  await joined
  assert.deepEqual(notices, [])
  assert.equal(gameMaintenanceSample.value.result.status.maintenance.phase, 'running')

  t.mock.timers.tick(1000)
  await setImmediate()
  assert.deepEqual(notices, [['success', '游戏本体已卸载。', `Test Game · #${jobId}`]])
  assert.equal(gameMaintenanceState.has(gameId), false)
  // 注销轮询和随后手动读取都不得重放同一终态。
  t.mock.timers.tick(5000)
  await setImmediate()
  assert.equal(polls, 2)
  await readGameInstallStatus(gameId)
  assert.equal(notices.length, 1)
})

test('前台等待同一次校验时只通知一次，再开面板不重播，重复校验仍通知', async t => {
  const terminal = () => status(report('verify', 'complete', { verifiedFiles: 8 }))
  const first = Promise.withResolvers()
  let polls = 0
  const notices = renderer(t, () => ++polls === 1 ? first.promise : terminal())
  await startGameMaintenance(request('verify'), () => reply(report('verify')), options)
  const joined = gameMaintenanceState.get(gameId)()
  // 界面的两次刷新应加入同一在途承诺，而不是各自等待一条新回执。
  const joinedAgain = gameMaintenanceState.get(gameId)()
  assert.equal(joinedAgain, joined)
  first.resolve(await terminal())
  await joined
  const notice = ['success', '游戏文件校验通过。', `Test Game · #${jobId} · 已校验 8 个文件。`]
  assert.deepEqual(notices, [notice])
  assert.equal(gameMaintenanceSample.value.result.status.maintenance.phase, 'complete')
  await readGameInstallStatus(gameId)
  assert.deepEqual(notices, [notice])

  // 同一个安装号允许再次校验，不能按安装号永久去重。
  await startGameMaintenance(request('verify'), () => reply(report('verify')), options)
  await setImmediate()
  assert.deepEqual(notices, [notice, notice])
})

for (const [action, phase, tone, title] of [
  ['apply', 'failed', 'error', '无法执行风控处理。'],
  ['restore', 'interrupted', 'warning', '维护任务已中断。'],
]) {
  test(`${action} 的读故障不等于操作失败，只通知真实的 ${phase}`, async t => {
    let polls = 0
    // 先让通信失败，再用真实回执验证错误级别和说明。
    const notices = renderer(t, () => ++polls === 1
      ? Promise.resolve({ error: 'offline' }) : status(report(action, phase, { error: 'host detail' })))
    await startGameMaintenance(request(action), () => reply(report(action)), options)
    await setImmediate()
    // 前台看到的是可重试的读取错误，不能把它当作后台维护终态。
    assert.equal(gameMaintenanceSample.value.result.status, null)
    assert.match(gameMaintenanceSample.value.result.error, /^offline/)
    assert.deepEqual(notices, [])
    t.mock.timers.tick(1000)
    await setImmediate()
    assert.equal(notices.length, 1)
    assert.deepEqual(notices[0].slice(0, 2), [tone, title])
    assert.match(notices[0][2], /host detail.*下载安装/)
    assert.equal(gameMaintenanceState.has(gameId), false)
  })
}

test('宿主的稳定错误代码按界面语言显示，并保留诊断号', async t => {
  const operationId = '00000000-0000-0000-0000-000000000001'
  const suffix = ` [诊断 ${operationId}]`
  const notices = renderer(t, () => status(report('apply', 'failed', {
    error: 'host failure' + suffix, errorCode: 'GAME_RULES_MOD_UNSUPPORTED',
  })))
  const english = { ...options, t: (key, params) => uiText('en', key, params) }
  const busy = { error: 'host busy', errorCode: 'GAME_OR_PREFIX_BUSY', operationId }
  // 命令拒绝交给调用页面显示，并且必须保留宿主的结构化原因。
  await assert.rejects(startGameMaintenance(request('apply'), () => Promise.resolve(busy), english), cause => {
    assert.equal(cause.cause, busy)
    const notice = gameErrorKey(cause)
    assert.equal(notice, gameErrorKey(busy))
    assert.equal(english.t(handledFailure('game_maintenance', cause, notice)), 'The game or prefix is in use. Try again later.' + suffix)
    return true
  })
  assert.equal(gameMaintenanceState.has(gameId), false)
  assert.deepEqual(notices, [])

  // 已受理后的终态则由后台负责，稳定原因码与诊断后缀不依赖面板是否打开。
  await startGameMaintenance(request('apply'), () => reply(report('apply')), english)
  await setImmediate()
  assert.equal(notices.length, 1)
  assert.ok(notices[0][2].includes('Mod management is not supported yet' + suffix))
  assert.ok(!notices[0][2].includes('host failure'))
})

test('页面恢复的旧终态、未受理命令及其他安装代次都不触发通知', async t => {
  let current = report('apply', 'complete')
  let installation = jobId
  const notices = renderer(t, () => status(current, installation))
  // 被动恢复到已完成页面不代表本窗口发起过操作。
  assert.equal((await readGameInstallStatus(gameId)).status.maintenance.phase, 'complete')
  await assert.rejects(startGameMaintenance(request('apply'), () => reply(current), options), /command failed/)
  assert.equal(gameMaintenanceState.has(gameId), false)

  // 即使受理成功，若后来读到不同安装代次也不能报告旧操作。
  // 相邻的大整数安装号故意只差一，转换为浮点数会导致错误匹配。
  current = report('apply', 'complete', { jobId: '9007199254740994' })
  installation = current.jobId
  await startGameMaintenance(request('apply'), () => reply(report('apply')), options)
  await setImmediate()
  assert.equal(gameMaintenanceState.has(gameId), false)
  assert.deepEqual(notices, [])
})

test('从详情页查看既有维护失败时不附加跳转提示', t => {
  const notices = renderer(t, () => assert.fail('查看已有回执不应发请求'))
  // 运行态不是可展开的结果；随后展示失败也不应启动轮询。
  showGameMaintenanceResult(report('verify'), 'Test Game', { t: options.t })
  showGameMaintenanceResult(report('verify', 'failed'), 'Test Game', { t: options.t })
  assert.deepEqual(notices, [['error', '游戏文件校验失败', `Test Game · #${jobId} · 校验游戏文件 · 宿主未提供详情。`]])
})

test('没有前台页面时只读检查在完整目标匹配后通知一次', async t => {
  const token = 'ab'.repeat(16)
  const update = { token, quality: '', version: '', phase: 'checking', added: 0, replaced: 0, downloadBytes: 0 }
  const notices = renderer(t, () => reply({ gameId, imported: { jobId }, externalUpdate: { ...update } }))
  await startGameDirectoryUpdate({ gameId, jobId, action: 'check', quality: '' }, () => reply({ ok: true }), options)
  const poll = gameMaintenanceState.get(gameId)
  await poll()
  assert.deepEqual(notices, [])
  update.phase = 'complete'
  update.version = '1.2.3'
  t.mock.timers.tick(1000)
  await setImmediate()
  assert.deepEqual(notices, [['success', options.t('game.update.complete'), `${gameId} · 1.2.3`]])
})
