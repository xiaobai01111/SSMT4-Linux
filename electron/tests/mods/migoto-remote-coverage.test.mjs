import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { failed, game, migotoWindow, task } from '../fixtures/coverage-migoto.mjs'

const provider = 'nexus', item = 42, file = 17
const download = { kind: 'download', provider, item, file, task }
const catalog = { kind: 'catalog', provider, query: '纹理', page: 2 }

test('来源、搜索及详情通过只读原生请求且不记录变更', async t => {
  // 有效详情可以来自不同站点，但只携带页面能选择的稳定 ID。
  const { request, events } = await migotoWindow(t)
  // 查询只包含站点与编号，网页域名和下载地址不进入 IPC 契约。
  for (const operation of [{ kind: 'sources' }, catalog, { kind: 'description', provider, item }, { kind: 'details', provider: 'gamebanana', item }]) {
    const value = { game, operation }
    assert.deepEqual(await request('remote-mods', value), { action: 'remote-mods', value })
  }
  assert.deepEqual(events, [])
})

test('保存和清除 Nexus 密钥是独立动作，不把内容记录到诊断', async t => {
  const { request, events } = await migotoWindow(t)
  const token = 'Nexus-fixture_token+123'
  // 使用非凭据的合成字符串，确认密钥字段只交付原生 stdin。
  for (const operation of [{ kind: 'save-nexus-token', token }, { kind: 'clear-nexus-token' }]) {
    const value = { game, operation }
    assert.deepEqual(await request('remote-mods', value), { action: 'remote-mods', value })
  }
  assert.equal(events.filter(entry => entry.event === 'remote-mods').length, 2)
  assert.doesNotMatch(JSON.stringify(events), /Nexus-fixture/)
})

test('不可识别的站点、直链及额外密钥字段不进入原生端', async t => {
  // 附件必须通过下载中心入队，旧同步入口即使参数齐全也要拒绝。
  const { request, binary } = await migotoWindow(t)
  // 搜索长度按 UTF-8 而非 JS 字符数限制；页码与远程编号必须为正整数。
  const operations = [{ ...catalog, query: '界'.repeat(86) }, { ...catalog, page: 10001 }, { ...catalog, provider: 'mirror' },
    download, { kind: 'details', provider, item: 0 },
    { kind: 'description', provider, item, url: 'https://example.org/mod' },
    { kind: 'sources', provider }, { kind: 'clear-nexus-token', token: 'no' }, { kind: 'save-nexus-token', token: 'non ascii 空格' }]
  for (const operation of operations) assert.deepEqual(await request('remote-mods', { game, operation }), failed)
  assert.deepEqual(await request('remote-mods', { game: 'bad/id', operation: { kind: 'sources' } }), failed)
  await assert.rejects(readFile(binary + '.calls'), { code: 'ENOENT' })
})
