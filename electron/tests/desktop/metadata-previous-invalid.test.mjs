import assert from 'node:assert/strict'
import { writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { bindMetadata } from '../../desktop/metadata.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

// 上一代只公开可恢复的业务类别和字段名，不接受当前代的动作。
const profile = {
  id: 'a'.repeat(64), kind: 'game_launch_profiles', key: 'demo', state: 'changed',
  fields: ['profile.info'], actions: ['restore'], generation: 2, source: 'previous',
}

test('拒绝上一代的无效报告', async t => {
  const { root } = await nativeWorkspace(t, 'test "$*" = "ui-metadata status"\ncat metadata.reply\n')
  const { contents, page, invoke } = ipcWindow()
  bindMetadata(contents, page, { root, session: { mode: 'recovery' } })
  // 原生替身每次只发布一个候选，失败只能来自当前变体。
  const status = async item => {
    const path = join(root, 'metadata.reply')
    await writeFile(path, JSON.stringify({ mode: 'recovery', pending: false, items: [item] })).catch(cause => {
      throw new Error('无法写入上一代元数据报告测试回执', { cause })
    })
    return invoke('ssmt4:metadata', 'status')
  }
  assert.deepEqual((await status(profile)).value.items, [profile])
  // 先验证完整报告可读，避免把所有请求都被拒绝当成校验成功。
  for (const [reason, changes] of [
    ['没有上一代的代次', { generation: 1 }],
    ['不支持的业务类别', { kind: 'migoto_importer_options' }],
    ['接受当前值的动作', { actions: ['restore', 'accept'] }],
    ['非字段名清单', { fields: 'profile.info' }],
  ]) {
    await t.test(reason, async () => {
      // 无效候选不能被悄悄过滤成成功的空报告。
      const reply = await status({ ...profile, ...changes })
      assert.equal(reply.errorCode, 'METADATA_OPERATION_FAILED')
      assert.equal(reply.value, undefined)
    })
  }
})
