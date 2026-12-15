import assert from 'node:assert/strict'
import { test } from 'node:test'
import { failed, game, migotoWindow, rejectedModRequests, task } from '../fixtures/coverage-migoto.mjs'

const workspace = 'overtone'

test('原生库只接受有版本的单项变更，不能挟带路径或改用 WWMI 指令', async t => {
  const { request } = await migotoWindow(t)
  const call = operation => request('mods', { game, task, workspace, operation })
  const revision = 'a'.repeat(64)
  const toggle = { kind: 'toggle', id: 'coat', enabled: false, revision }
  // 目录来自游戏和任务，传入额外字段时在原生进程启动前拒绝。
  for (const invalid of [{ ...toggle, path: '/tmp' }, { kind: 'import', path: '/tmp' }]) {
    assert.deepEqual(await call(invalid), failed)
  }
  for (const operation of [toggle, { kind: 'list' }, { kind: 'apply', name: '默认', revision }, { kind: 'remove', id: 'coat', revision }]) {
    assert.deepEqual((await call(operation)).value, { game, task, workspace, operation })
  }
})

test('原生库在取得租约之前拒绝无修订、无效修订及批量请求', async t => {
  const denied = await rejectedModRequests(t)
  // 版本和动作只能由原生库协议解释，窗口没有独立的版本规则。
  const toggle = { kind: 'toggle', id: 'coat', enabled: false, revision: 'a'.repeat(64) }
  for (const operation of [{ ...toggle, revision: 'old' }, { ...toggle, enabled: 1 },
    { kind: 'change', action: 'enable', ids: ['a'] }, { kind: 'delete', name: 'abc' }]) {
    await denied('mods', { game, task, workspace, operation })
  }
})

test('Overtone 导入只注入主进程选择的路径，封面只返回图像回执', async t => {
  // 文件选择器回执是原生助手能得到路径的唯一入口。
  const { request } = await migotoWindow(t, async kind => ({ filePaths: ['/selected/' + kind] }))
  const operation = { kind: 'import-archive' }
  const reply = await request('mods', { game, task, workspace, operation })
  assert.deepEqual(reply.value.operation, { ...operation, path: '/selected/import-archive' })
  // 列表动作正常返回的 JSON 不能作为图像载荷透传。
  const cover = { game, task, workspace, operation: { kind: 'cover', id: 'coat' } }
  assert.ok((await request('mods', cover)).error)
  // 助手负责签名验证，此处只检查封面回执的传输形状。
  const valid = await migotoWindow(t, undefined, `cat >/dev/null; echo '{"image":"data:image/png;base64,iVBORw0KGgo="}'`)
  assert.deepEqual(await valid.request('mods', cover), { image: 'data:image/png;base64,iVBORw0KGgo=' })
})
