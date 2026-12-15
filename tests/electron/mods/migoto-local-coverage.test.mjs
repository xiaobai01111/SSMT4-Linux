import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { failed, game, migotoWindow, modOrigin, rejectedModRequests, task } from '../fixtures/coverage-migoto.mjs'

const requestMods = operation => ({ game, task, workspace: 'dx11', operation })

test('本地 Mod 列表和变更保留当前任务号及选中项', async t => {
  // 原始任务号大于 JS 安全整数范围，禁止截断后作用到邻近安装。
  const { request, events } = await migotoWindow(t)
  const list = requestMods({ kind: 'list' })
  const listed = await request('mods', list)
  assert.deepEqual(listed, { action: 'mods', value: list })
  // 读取不会制造写入日志，真正的启用、禁用及卸载才产生完成回执。
  assert.deepEqual(events, [])
  for (const action of ['enable', 'disable', 'uninstall']) {
    const value = requestMods({ kind: 'change', action, ids: ['模组 1', 'mod-2'] })
    const result = await request('mods', value)
    assert.deepEqual(result, { action: 'mods', value })
  }
  assert.equal(events.filter(entry => entry.event === 'mods' && entry.level === 'INFO').length, 3)
})

test('以原生选择器为导入的唯一路径来源，支持目录和压缩包', async t => {
  const chosen = [], paths = { import: '/tmp/我的 Mods', 'import-archive': '/tmp/mod.7z' }
  const { request } = await migotoWindow(t, kind => {
    chosen.push(kind)
    return { canceled: false, filePaths: [paths[kind]] }
  })
  // 选择路径只注入冻结的副本，渲染器提供的草稿不会被反向修改。
  const operations = [{ kind: 'import' }, { kind: 'import-archive' }]
  for (const operation of operations) {
    const input = requestMods(Object.freeze(operation))
    const context = operation.kind === 'import' ? modOrigin : {}
    const value = { ...input, operation: { ...operation, path: paths[operation.kind], ...context } }
    const result = await request('mods', input)
    assert.deepEqual(result, { action: 'mods', value })
  }
  assert.deepEqual(chosen, ['import', 'import-archive'])
})

test('文件夹导入必须有受信任的会话，不能沿用对话框打开之前的授权', async t => {
  let context = modOrigin
  const denied = await rejectedModRequests(t, () => {
    context = undefined
    return { canceled: false, filePaths: ['/tmp/selected'] }
  }, () => context)
  // 源档案在选择期间关闭。宿主必须在访问工作区前拒绝，不能用缺省偏好重发导入。
  await denied('mods', requestMods({ kind: 'import' }))
})

test('取消、空选择及导航后的文件回执均不修改工作区', async t => {
  // 用可控回执模拟导航发生在用户确认之前，而不是依赖真实定时器。
  const selection = Promise.withResolvers()
  const choices = [{ canceled: true, filePaths: [] }, { canceled: false, filePaths: [] }, selection.promise]
  const { request, contents, binary, events } = await migotoWindow(t, () => choices.shift())
  const input = requestMods({ kind: 'import' })
  const canceled = await request('mods', input)
  assert.equal(canceled, null)
  const empty = await request('mods', input)
  assert.deepEqual(empty, failed)
  const pending = request('mods', input)
  // 用户可在原生文件框打开后切换主文档，旧页面不能取回文件路径。
  contents.mainFrame.url = 'file:///app/other.html'
  selection.resolve({ canceled: false, filePaths: ['/tmp/selected'] })
  assert.deepEqual(await pending, failed)
  assert.deepEqual(events, [])
  await assert.rejects(() => readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('缺少冻结任务号或含有任意路径的本地操作在选择器前拒绝', async t => {
  // 导入时携带路径即使指向有效文件也不应触发磁盘访问。
  let pickerCalls = 0
  const { request, binary } = await migotoWindow(t, () => { pickerCalls++; return { canceled: true, filePaths: [] } })
  // 非法选择来自 IPC 输入；拒绝后没有文件框，也没有原生助手调用记录。
  const operations = [{ kind: 'import', enabled: true }, { kind: 'import', ...modOrigin },
    { kind: 'list', path: '/tmp/mod' }, { kind: 'import', enabled: 1 }, { kind: 'import-archive', path: '/tmp/mod.zip' },
    { kind: 'change', action: { uninstall: null }, ids: ['a'] }, null]
  for (const operation of operations) {
    const result = await request('mods', requestMods(operation))
    assert.deepEqual(result, failed)
  }
  for (const id of [0, '0', '01', '12345678901234567890']) {
    const result = await request('mods', { game, task: id, workspace: 'dx11', operation: { kind: 'list' } })
    assert.deepEqual(result, failed)
  }
  assert.equal(pickerCalls, 0)
  await assert.rejects(() => readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('拒绝旧版任务工作区读写请求，清单操作仍须指定工作区', async t => {
  const { request, binary } = await migotoWindow(t)
  // 即使请求中的游戏、安装号和工作区都有效，也不能转发已撤销的旧入口。
  for (const value of [{ game, task }, { game, task, workspace: 'dx12' }]) {
    assert.deepEqual(await request('mod-workspace', value), failed)
  }
  assert.deepEqual(await request('mod-workspace', { game, task, workspace: null }), failed)
  assert.deepEqual(await request('mods', { game, task, workspace: null, operation: { kind: 'list' } }), failed)
  await assert.rejects(() => readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('Rust 在访问任务前拒绝未知工作区和非法选择', async t => {
  const denied = await rejectedModRequests(t)
  // 这些文本在 IPC 中可无损传输，只有服务端了解工作区和条目协议。
  for (const workspace of ['../Mods', 'shared', 'DX12']) {
    await denied('mods', { game, task, workspace, operation: { kind: 'list' } })
  }
  for (const [action, ids] of [['enable', []], ['disable', ['x'.repeat(513)]], ['delete', ['anything']], ['enable', [7]]]) {
    await denied('mods', requestMods({ kind: 'change', action, ids }))
  }
})
