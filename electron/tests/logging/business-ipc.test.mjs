import assert from 'node:assert/strict'
import test from 'node:test'
import { bindOperation } from '../../shared/business-ipc.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { ipcWindow } from '../fixtures/coverage-ipc.mjs'

function binding(run, policy, options) {
  const { contents, invoke, page } = ipcWindow()
  const electron = [], native = []
  // 分开观察两个来源，避免一次原生故障同时被错报为桌面故障。
  attachDiagnostics(contents, { electron: item => electron.push(item), native: item => native.push(item) })
  // 输入可以包含私有业务字段，但登记的上下文只包含操作标识。
  bindOperation(contents, { page, channel: 'fixture', ...options }, (_event, input) => ({
    module: 'settings', event: 'access', code: 'SETTINGS', ...policy, run: id => run(input, id),
  }))
  return { electron, native, call: input => invoke('fixture', input) }
}

test('原生已记录、原生待转交和未记录的失败由同一入口区分', async () => {
  const stale = 'ab075bb3-7b09-4ccc-a11d-c91995c14370'
  const { electron, native, call } = binding(({ mode }, id) => {
    // 已记录回执不一定由当前函数生成；只有本次操作号才有权抑制重复诊断。
    if (mode === 'recorded') return { error: `拒绝 [诊断 ${id}]`, operationId: id }
    if (mode === 'stale') return { error: '已变更', operationId: stale, errorCode: 'CHANGED', generation: 7 }
    if (mode === 'save') return
    const error = Object.assign(new Error('助手断开'), { operationId: id })
    if (mode === 'native') error.native = { level: 'ERROR', cause: '助手断开', operationId: id }
    throw error
  })
  const recorded = await call({ mode: 'recorded' })
  // 已格式化的 UI 提示只能有一个后缀；不能靠第二次写入来确认第一次。
  assert.equal(recorded.error, `拒绝 [诊断 ${recorded.operationId}]`)
  assert.deepEqual([electron, native], [[], []])
  const forwarded = await call({ mode: 'native' })
  assert.deepEqual(native, [{ level: 'ERROR', cause: '助手断开', operationId: forwarded.operationId }])
  // 分配过编号不等于已记录：助手没有交付故障帧时必须由 Electron 补记。
  const disconnected = await call({ mode: 'disconnected' })
  const revised = await call({ mode: 'stale', token: 'private-input-fixture' })
  assert.deepEqual(electron.map(row => [row.operationId, row.cause]), [
    [disconnected.operationId, '助手断开'], [revised.operationId, '已变更'],
  ])
  assert.notEqual(revised.operationId, stale)
  // 修订号和业务错误码是调用方继续操作的依据，不能在附加诊断时丢失。
  assert.deepEqual(revised, { error: `已变更 [诊断 ${revised.operationId}]`, operationId: revised.operationId, errorCode: 'CHANGED', generation: 7 })
  const serialized = JSON.stringify(electron)
  assert.doesNotMatch(serialized, /private-input-fixture/)
  // 没有返回值的写操作也可以正常完成，不等于用户取消。
  assert.equal(await call({ mode: 'save' }), undefined)
  assert.equal(electron.at(-1).level, 'INFO')
})

test('串行的轮询失败不中断后续请求，取消不算恢复', async () => {
  const entered = Promise.withResolvers(), release = Promise.withResolvers(), order = []
  const { call, electron } = binding(async mode => {
    order.push(mode)
    if (mode === 'reject') {
      entered.resolve()
      await release.promise
      throw new Error('设备离线')
    }
    if (mode === 'cancel') return { status: 'canceled' }
    return mode === 'ok' ? { online: true } : { error: '设备离线' }
  }, { polling: true }, { serial: true })
  const modes = ['reject', 'cancel', 'offline', 'ok', 'offline']
  const pending = Promise.all(modes.map(call))
  await entered.promise
  // 不靠延时判断队列：首个回执尚未放行，后续操作不能开始。
  assert.deepEqual(order, ['reject'])
  release.resolve()
  const [first, canceled, repeated, ok, again] = await pending
  assert.deepEqual(order, modes)
  assert.deepEqual(canceled, { status: 'canceled' })
  assert.deepEqual(ok, { online: true })
  // 轮询的抛出错误和结构化回执是同一技术原因；只有重新上线才开启新一轮。
  assert.equal(repeated.operationId, first.operationId)
  assert.notEqual(again.operationId, first.operationId)
  assert.deepEqual(electron.map(row => row.level), ['ERROR', 'INFO', 'ERROR'])
})
