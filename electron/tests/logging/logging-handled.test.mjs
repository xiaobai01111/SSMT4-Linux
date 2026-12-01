import assert from 'node:assert/strict'
import test from 'node:test'
import { handledFailure, pollRecovered } from '../../../src/diagnostics/operations.ts'

test('配置解析错误保留原文，宿主回执和重复轮询复用原始编号', t => {
  const events = []
  globalThis.window = { ssmt4Logging: { async write(event) { events.push(event) } } }
  t.after(() => { delete globalThis.window })
  // 解析器引用的内容属于原始错误；只放入诊断，不拼进面向用户的提示。
  const bad = new SyntaxError('unexpected private_profile_input at position 19')
  const fields = { gameId: 'demo' }
  const notice = handledFailure('profile_import', bad, { notice: '导入失败', ...fields })
  const [entry] = events
  assert.ok(notice.endsWith('[诊断 ' + entry.operationId + ']'))
  assert.equal(entry.cause, bad.message)
  assert.equal(entry.gameId, 'demo')
  assert.equal(entry.stack, bad.stack)
  assert.doesNotMatch(notice, /private_profile_input/)
  // 转交来自原生端的编号时，页面仍显示原始提示。
  assert.equal(handledFailure('profile_import', new Error(notice), { notice: notice, ...fields }), notice)
  // 没有文本后缀的结构回执也沿用宿主编号，避免上报同一故障两次。
  assert.equal(handledFailure('profile_import', { error: '宿主拒绝', operationId: entry.operationId }, '导入失败'), notice)
  const batch = '1-18e-aa'
  const native = { error: '缓存清理失败', operationId: batch }
  assert.equal(handledFailure('cache_cleanup', new Error(native.error, { cause: native }), '清理失败'), `清理失败 [诊断 ${batch}]`)
  const composed = `清理失败 [Diagnostic ${batch}] · 可在历史中重试`
  assert.equal(handledFailure('cache_cleanup', new Error(composed, { cause: { error: '远端拒绝' } }), '清理失败'), `清理失败 [诊断 ${batch}]`)
  assert.equal(handledFailure('cache_cleanup', new Error('无回执'), composed), composed)
  assert.equal(events.length, 1)
  const poll = () => handledFailure('game_status', new Error('无回执'), { notice: '读取失败', ...fields, polling: true })
  const first = poll()
  assert.equal(poll(), first)
  assert.equal(events.length, 2)
  // 一旦恢复，再次中断是新故障，不能继承上一轮的编号。
  pollRecovered('game_status', fields)
  assert.notEqual(poll(), first)
  assert.equal(events.length, 3)
})
