import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { failed, game, migotoWindow, rejectedModRequests } from '../fixtures/coverage-migoto.mjs'

test('配置读取、库版本选择和部署使用独立助手动作', async t => {
  const { root, request, events } = await migotoWindow(t)
  assert.deepEqual(await request('read'), { enabled: false })
  // 轮询不落日常日志，保存或部署才产生完成记录。
  for (const action of ['local', 'releases']) {
    const value = { source: game }
    assert.deepEqual(await request(action, value), { action, value })
  }
  assert.deepEqual(events, [])
  const value = { enabled: true }, packages = { library: '1.2.0', importer: '2.3.0' }
  const target = { importer: game, taskId: '42', mode: 'dx11' }
  const snapshot = { ...target, packages }
  assert.deepEqual(await request('save', value), { action: 'save', value })
  // 部署只能传递任务和版本，不能再要求宿主启动 Electron 工作器。
  assert.deepEqual(await request('deploy', snapshot), { runtime: '', directory: root, snapshot })
  assert.deepEqual(await request('undeploy', target), { action: 'undeploy', value: target })
  assert.deepEqual(events.map(entry => [entry.event, entry.level]), [['save', 'INFO'], ['deploy', 'INFO'], ['undeploy', 'INFO']])
})

test('每种部署协议均可撤销，移除来源后的清理只传游戏、任务与模式', async t => {
  const { request } = await migotoWindow(t)
  const taskId = '9007199254740993'
  for (const mode of ['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12', 'overtone']) {
    const value = { importer: game, taskId, mode }
    assert.deepEqual(await request('undeploy', value), { action: 'undeploy', value })
    const target = { gameId: game, taskId, mode }
    assert.deepEqual(await request('undeploy-retired', target), { action: 'undeploy-retired', value: target })
  }
  const retired = { gameId: game, taskId, mode: 'dx11' }
  // 已失效的映射不接受新的部署材料，也不会根据传入的导入器寻找其他任务。
  for (const extra of [{ importer: game }, { gameId: '../game' }, { taskId: 1 }, { packages: { library: '', importer: '' } }]) {
    assert.deepEqual(await request('undeploy-retired', { ...retired, ...extra }), failed)
  }
})

test('原生部署入口拒绝伪造模式、位置数组与路径版本', async t => {
  const denied = await rejectedModRequests(t)
  const taskId = '42'
  // 不能通过对象键转换或原型链绕过模式枚举。
  for (const mode of [null, ['dx11'], { dx11: null }, '', 'constructor', 'wwmi-dx12-rt', '../dx12']) {
    await denied('undeploy-retired', { gameId: game, taskId, mode })
    await denied('undeploy', { importer: game, taskId, mode })
  }
  // 必须使用具名版本对；可用的原生部署来源不由页面路径决定。
  for (const packages of [{ library: '../v1', importer: 'v1' }, ['one', 'two']]) {
    await denied('deploy', { importer: game, taskId, mode: 'dx11', packages })
  }
})

test('越权、额外字段与 UTF-8 超限草稿不会执行助手', async t => {
  const { request, event, contents, handlers, binary } = await migotoWindow(t)
  // 对象字符预算与序列化字节预算不同；中文草稿能触发第二重限制。
  assert.deepEqual(await request('save', { note: '界'.repeat(22000) }), { error: 'MOD_MANAGEMENT_PACKET_TOO_LARGE' })
  const target = { importer: game, taskId: '42', mode: 'dx11' }
  // 拒绝的动作不能触碰宿主；直接核对助手调用文件而不只看 IPC 回执。
  const requests = [['read', {}], ['rebuild', {}], ['save', []], ['save', {}, {}], ['local', { source: '../outside' }],
    ['releases', { source: game, refresh: true }], ['undeploy', { ...target, importer: 'http://example.org' }],
    ['undeploy', { ...target, taskId: 42 }], ['undeploy', { ...target, path: '/tmp/extra' }]]
  for (const args of requests) assert.deepEqual(await request(...args), failed)
  const handle = handlers.get('ssmt4:mod-management')
  assert.deepEqual(await handle({ ...event, senderFrame: { url: contents.mainFrame.url } }, 'read'), failed)
  await assert.rejects(readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('本地原生错误携带诊断引用，不能解析的回执使用服务降级提示', async t => {
  // 即使标准输出失败，也不能把助手原始回执或命令附到反馈。
  const { request, events } = await migotoWindow(t)
  const malformed = await request('save', { fixture: 'malformed' })
  assert.equal(malformed.error, 'MOD_MANAGEMENT_UNAVAILABLE')
  assert.equal(malformed.operationId, events[0].operationId)
  // 关联错误保留助手提供的可处理原因，技术错误不会原样出现在渲染回执。
  const native = await request('save', { fixture: 'missing' })
  assert.equal(native.error, '安装登记已更新')
  assert.equal(native.operationId, events[1].operationId)
  assert.notEqual(native.operationId, malformed.operationId)
})

test('移除部署和全局禁用保留不同业务代码与原生诊断编号', async t => {
  // 全局禁用保留已有部署；显式移除才允许尝试清理此次登记。
  const { request, events } = await migotoWindow(t, undefined, `
    command="$2"
    body=$(cat)
    test "$1" = ui-mod-management
    case "$command:$body" in
      'save:{"enabled":false}') issue=MIGOTO_DEPLOYMENT_KEPT; params='' ;;
      'undeploy:{"importer":"wwmi","taskId":"42","mode":"dx11"}')
        issue=MIGOTO_CLEANUP_PARTIAL; params=',"errorParams":{"task":"42","mode":"dx11"}' ;;
      *) exit 2 ;;
    esac
    printf '{"kind":"businessError","operationId":"%s","errorCode":"%s"%s}\\n' "$SSMT4_OPERATION_ID" "$issue" "$params" >&2
    printf '{"operationId":"%s","level":"ERROR","cause":"未完成清理"}\\n' "$SSMT4_OPERATION_ID" >&2
    exit 65
  `)
  const kept = await request('save', { enabled: false })
  const partial = await request('undeploy', { importer: game, taskId: '42', mode: 'dx11' })
  assert.equal(kept.errorCode, 'MIGOTO_DEPLOYMENT_KEPT')
  assert.equal(kept.errorParams, undefined)
  assert.equal(partial.errorCode, 'MIGOTO_CLEANUP_PARTIAL')
  assert.deepEqual(partial.errorParams, { task: '42', mode: 'dx11' })
  assert.notEqual(kept.operationId, partial.operationId)
  assert.deepEqual(events.map(entry => [entry.level, entry.operationId]), [['ERROR', kept.operationId], ['ERROR', partial.operationId]])
})
