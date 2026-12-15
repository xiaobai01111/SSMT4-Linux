import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { failed, game, migotoWindow, rejectedModRequests, task } from '../fixtures/coverage-migoto.mjs'

// 使用资源可声明的新来源键，固定站点名的检查不能碰巧通过。
const provider = 'fixture-mirror', item = 42, file = 17
const catalog = { kind: 'catalog', provider, query: '纹理', page: 2 }

// 输入只写入临时测试目录。合成助手可以分别模拟这些公开结果和损坏的回执。
const script = `
  test "$#:$1:$2" = '2:ui-mod-management:remote-mods' || exit 1
  body=$(cat)
  printf '%s\\n' "$body" >> "$0.calls"
  case "$body" in
    *'"kind":"sources"'*) echo '{"providers":[],"websites":{},"available":true}' ;;
    *'"kind":"catalog"'*) echo '{"items":[],"more":false}' ;;
    *'"kind":"description"'*) echo '{"description":"","images":[]}' ;;
    *'"kind":"details"'*) echo '{"name":"fixture","files":[]}' ;;
    *'"token":"bad-reply"'*) echo '{"token":"should-not-be-forwarded"}' ;;
    *'"kind":"save-credential"'*) echo 'true' ;;
    *'"kind":"clear-credential"'*) echo 'false' ;;
  esac
`

test('来源、搜索及详情通过只读原生请求且不记录变更', async t => {
  const { request, events, binary } = await migotoWindow(t, undefined, script)
  // 原生助手提供公开对象，测试从独立文件比对实际收到的请求。
  const cases = [
    [{ kind: 'sources' }, { providers: [], websites: {}, available: true }],
    [catalog, { items: [], more: false }],
    [{ kind: 'description', provider, item }, { description: '', images: [] }],
    [{ kind: 'details', provider: 'fixture-public', item }, { name: 'fixture', files: [] }],
  ]
  for (const [operation, value] of cases) assert.deepEqual(await request('remote-mods', { game, operation }), value)
  const calls = (await readFile(binary + '.calls', 'utf8')).trim().split('\n').map(line => JSON.parse(line))
  assert.deepEqual(calls, cases.map(([operation]) => ({ game, operation })))
  assert.deepEqual(events, [])
})

test('凭据只交给原生输入，保存和清除回执只转发状态', async t => {
  const { request, events, binary } = await migotoWindow(t, undefined, script)
  // 使用合成令牌，检测测试调度是否意外把请求正文作为诊断参数。
  const token = 'fixture_token+123'
  const cases = [[{ kind: 'save-credential', provider, token }, true], [{ kind: 'clear-credential', provider }, false]]
  for (const [operation, reply] of cases) assert.equal(await request('remote-mods', { game, operation }), reply)
  // 原生进程成功退出仍需验证回执。公开结果只包含布尔配置状态。
  const invalid = await request('remote-mods', { game, operation: { kind: 'save-credential', provider, token: 'bad-reply' } })
  assert.equal(typeof invalid.error, 'string')
  assert.doesNotMatch(JSON.stringify(invalid), /should-not-be-forwarded/)
  assert.match(await readFile(binary + '.calls', 'utf8'), /fixture_token\+123/)
  assert.equal(events.filter(entry => entry.event === 'remote-mods').length, 3)
  assert.doesNotMatch(JSON.stringify(events), /fixture_token|bad-reply|should-not-be-forwarded/)
})

test('直链、同步下载、非文本标识和多余字段不进入原生端', async t => {
  const { request, binary } = await migotoWindow(t, undefined, script)
  // 这些字段与窗口动作不匹配，不应调用原生进程。
  const operations = [
    { kind: 'download', provider, item, file, task }, { ...catalog, provider: { provider: null } },
    { kind: 'description', provider, item, url: 'https://example.org/mod' }, { kind: 'details', provider, item: 0 },
    { kind: 'sources', provider }, { kind: 'clear-credential', provider, token: 'no' },
  ]
  for (const operation of operations) assert.deepEqual(await request('remote-mods', { game, operation }), failed)
  assert.deepEqual(await request('remote-mods', { game: 'bad/id', operation: { kind: 'sources' } }), failed)
  await assert.rejects(readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('Rust 拒绝活动资源未声明的来源、超限搜索和无效密钥', async t => {
  // 用真实原生进程验证语法合法但没有资源声明的来源。
  const denied = await rejectedModRequests(t)
  const operations = [
    { ...catalog, query: '界'.repeat(86) }, { ...catalog, page: 10001 }, catalog,
    { kind: 'save-credential', provider, token: 'non ascii 空格' },
  ]
  // 目录页码与 UTF-8 字节上限属于业务校验，桥不复述这些边界。
  for (const operation of operations) await denied('remote-mods', { game, operation })
})
