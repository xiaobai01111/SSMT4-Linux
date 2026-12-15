import assert from 'node:assert/strict'
import { writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { bindMetadata } from '../../../electron/ipc/recovery/metadata.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

// 真实助手读取的是测试填写的那一帧，写入失败不能误用前一次回执。
async function publishFrame(root, reply) {
  await writeFile(join(root, 'metadata.reply'), JSON.stringify(reply)).catch(cause => {
    throw new Error('无法写入元数据测试回执', { cause })
  })
}

// 上一代只公开可恢复的业务类别和字段名，不接受当前代的动作。
const profile = {
  id: 'a'.repeat(64), kind: 'game_launch_profiles', key: 'demo', state: 'changed',
  fields: ['profile.info'], actions: ['restore'], generation: 2, source: 'previous',
}

test('只转发原生报告中的公开字段，拒绝用嵌套对象替换字段名', async t => {
  const { root } = await nativeWorkspace(t, 'test "$*" = "ui-metadata status"\ncat metadata.reply\n')
  const { contents, page, invoke } = ipcWindow()
  contents.isDestroyed = () => false
  bindMetadata(contents, page, { root, session: { mode: 'recovery' } })
  // 原生替身每次只发布一个候选，失败只能来自当前变体。
  const status = async item => {
    await publishFrame(root, { mode: 'recovery', pending: false, items: [item] })
    return invoke('ssmt4:metadata', 'status')
  }
  assert.deepEqual((await status({ ...profile, witness: 'private' })).value.items, [profile])
  // 先验证完整报告可读，避免把所有请求都被拒绝当成校验成功。
  for (const [reason, changes] of [
    ['非字段名清单', { fields: 'profile.info' }],
    ['夹带现场数据', { fields: [{ name: 'profile.info', value: 'private' }] }],
    ['回执含内部票据', { receiptGroup: { id: 'private' } }],
  ]) {
    await t.test(reason, async () => {
      // 无效候选不能被悄悄过滤成成功的空报告。
      const reply = await status({ ...profile, ...changes })
      assert.equal(reply.errorCode, 'METADATA_OPERATION_FAILED')
      assert.equal(reply.value, undefined)
    })
  }
})

test('重启只接受本次读取的完整控制帧，不能从待办或残缺报告推断许可', async t => {
  const { root } = await nativeWorkspace(t, 'test "$*" = "ui-metadata restart"\ncat metadata.reply\n')
  const { contents, page, invoke } = ipcWindow()
  contents.isDestroyed = () => false
  const restart = t.mock.fn()
  bindMetadata(contents, page, { root, session: { mode: 'recovery' }, restart })
  const value = { mode: 'recovery', pending: true, items: [] }
  const respond = async reply => {
    await publishFrame(root, reply)
    return invoke('ssmt4:metadata', 'restart')
  }
  // 非法控制值、隐藏的额外指令和缺项报告都不能触发重启。
  assert.deepEqual(await respond({ restart: false, value }), { value })
  for (const frame of [value, { restart: 'true', value }, { restart: true, value, command: 'private' }, { restart: true, value: {} }]) {
    assert.equal((await respond(frame)).errorCode, 'METADATA_OPERATION_FAILED')
  }
  assert.equal(restart.mock.callCount(), 0)
  // 只有合法控制帧放行之后才会调用宿主，许可本身不进入公开报告。
  assert.deepEqual(await respond({ restart: true, value }), { value })
  assert.equal(restart.mock.callCount(), 1)
})
