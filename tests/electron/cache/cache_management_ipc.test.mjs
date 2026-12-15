import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'

const scanId = '12-abc-1'
// 最大容量和零天都由 Rust 的 u32 契约允许，桥接不得另行限制业务取值。
const policy = { enabled: true, limitGiB: 0xffffffff, retentionDays: 0, onStartup: false }
const saved = { saved: policy, active: policy, activeIssue: null }
const broken = { saved: null, active: null, activeIssue: '启动时字段损坏', savedIssue: '字段损坏', defaults: policy }

test('缓存 IPC 只允许当前主帧且不会忽略任何多余参数', async t => {
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, saved) })
  const { cache, contents, event, call } = windowFor(client)
  // 相同 URL 的子帧、其他窗口和外部地址都不能借用已注册的缓存通道。
  assert.equal(await cache({ ...event, senderFrame: { ...event.senderFrame } }, 'cacheScan'), null)
  assert.equal(await cache({ ...event, sender: {} }, 'cacheScan'), null)
  contents.mainFrame.url = 'file:///other/index.html#/settings?section=cache-management'
  assert.equal(await cache(event, 'cacheScan'), null)
  contents.mainFrame.url = 'file:///app/index.html#/settings?section=cache-management'
  assert.equal(await call('cacheScan'), null)

  // 选择、路径、执行命令和下载通道的白名单都不能混进当前盘点/设置接口。
  // 分类省略才是默认范围，显式空值或原型继承来的同名键都不可用。
  const invalid = [['cacheScan', {}], ['cachePolicy', undefined], ['cacheStatus', '/tmp/file'],
    ['cacheSummary', scanId, 0], ['cacheSummary', scanId, 'constructor'], ['cacheSummary', scanId, undefined],
    ['cachePage', scanId], ['cachePage', scanId, '0'],
    ['cachePage', scanId, -1], ['cachePage', scanId, 1.5], ['cachePage', scanId, 2 ** 53],
    ['cachePage', scanId, 0, []], ['cacheSavePolicy', null], ['cacheSavePolicy', { ...policy, path: '/tmp' }],
    ['cacheSavePolicy', { ...policy, limitGiB: 2 ** 32 }], ['cacheSavePolicy', { ...policy, retentionDays: -1 }],
    ['cacheSavePolicy', { ...policy, onStartup: undefined }], ['cacheSavePolicy', policy, 'extra'],
    ['cacheClean', scanId], ['clearHistory']]
  for (const args of invalid) assert.equal(await cache(event, ...args), null)
  assert.deepEqual(requests, [])
})

const status = { operationId: scanId, phase: 'partial', processed: 61, issueCount: 1,
  issues: ['资源目录或恢复区的业务锁忙'], issueCodes: ['cache.reason.resourceBusy'] }
// 容量跨越 JS 安全整数边界，未知硬链接只参与计量，不能进入选中集合。
const page = { items: [{ id: '50', source: null, taskId: null, label: '未知归属', name: '保留.zip',
  gameDownloadBlock: false,
  groupId: 'g0', groupFiles: 61, groupAllocated: '9007199254740993', state: 'Unknown', selectable: false,
  reason: '没有业务凭据', reasonCode: 'cache.reason.unownedEntry',
  allocated: '9007199254740993', estimated: '0', shared: true, directory: false, orphaned: false, count: 11 }], next: null }
// 两类可释放对象都传计数，零分配块不能代替数量字段。
const summary = { files: 61, items: 61, displayRows: 51, safeItems: 0, retainedItems: 0, allocated: '9007199254740993',
  estimated: '0', safe: '0', retained: '0',
  unknown: '9007199254740993', shared: '9007199254740993', inUse: '0', recoveryRequired: '0',
  capacity: { limit: '0', over: '9007199254740993', protected: '9007199254740993', reasons: ['Unknown', 'Partial'] },
  sources: ['download', 'game_install', 'proton', 'resource_updater', 'logs'].map(source => ({ source, allocated: '0', files: 0 })) }

test('缓存 IPC 保留原生进度、十进制容量、分页游标和策略修复回执', async t => {
  const values = [{ operationId: scanId }, status, summary, page, broken, { ...saved, active: null, activeIssue: broken.activeIssue }]
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, values[requests.length - 1]) })
  const { cache, event } = windowFor(client)
  const inputs = [['cacheScan'], ['cacheStatus', scanId], ['cacheSummary', scanId], ['cachePage', scanId, 50],
    ['cachePolicy'], ['cacheSavePolicy', policy]]
  // 哈希路由或分页位置不会改变当前文档所能使用的固定动作集。
  for (const [index, args] of inputs.entries()) assert.deepEqual(await cache(event, ...args), { value: values[index] })
  assert.deepEqual(requests, [{ op: 'cacheScan' }, { op: 'cacheStatus', operationId: scanId }, { op: 'cacheSummary', scanId },
    { op: 'cachePage', scanId, offset: 50 }, { op: 'cachePolicy' }, { op: 'cacheSavePolicy', policy }])
})

test('缓存 IPC 拒绝不同扫描号、失真容量和损坏的草稿', async t => {
  // 校验边界按原生回执语义区分场景，不能把协议变化误读为零字节或保存成功。
  const values = [{ ...status, operationId: '12-abc-2' }, { ...summary, allocated: 9007199254740992 },
    { ...summary, sources: [null] }, { ...page, items: [null] }, { ...broken, defaults: {} }]
  const { client } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event } = windowFor(client)
  const inputs = [['cacheStatus', scanId], ['cacheSummary', scanId], ['cacheSummary', scanId],
    ['cachePage', scanId, 0], ['cacheSavePolicy', policy]]
  for (const args of inputs) assert.equal((await cache(event, ...args)).error, 'DOWNLOAD_INVALID_REPLY')
})

test('分类请求只认固定来源，省略分类时不主动填写来源', async t => {
  const logs = { ...page, items: [{ ...page.items[0], source: 'logs' }] }
  const started = { operationId: '12-abc-2' }
  const expected = [summary, logs, started, { previewId: '12-abc-3', projects: 0, items: 0,
    files: 0, estimated: '0', retained: '0', retainedItems: 0 }]
  const values = [...expected, page, logs]
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event } = windowFor(client)
  const inputs = [['cacheSummary', scanId], ['cachePage', scanId, 0],
    ['cacheCleanSafe', scanId], ['cachePreview', scanId, 'allUnused']]
  // 来源只接受固定代码，不能传空值、路径或给非分类动作增加权限参数。
  for (const args of inputs) assert.equal(await cache(event, ...args, '/tmp/logs'), null)
  assert.equal(await cache(event, 'cacheStatus', scanId, 'logs'), null)
  assert.deepEqual(requests, [])
  for (const [index, args] of inputs.entries()) {
    assert.deepEqual(await cache(event, ...args, 'logs'), { value: expected[index] })
    assert.equal(requests[index].source, 'logs')
  }
  assert.deepEqual(await cache(event, 'cachePage', scanId, 0), { value: page })
  assert.equal(Object.hasOwn(requests.at(-1), 'source'), false)
  assert.deepEqual(await cache(event, 'cachePage', scanId, 0, 'logs'), { value: logs })
})

test('缓存 IPC 按展示行分页并拒绝失真的行数、合并计数和续页', async t => {
  const rows = Array.from({ length: 50 }, (_, id) => ({ ...page.items[0], id: String(id), count: 1 }))
  const first = { items: rows, next: 50 }
  // 主表续页按合并后的行数递增，不能按每行内含的文件数跳页。
  const badSummaries = [undefined, '51', 1.5, -1, 2 ** 53].map(displayRows => ({ ...summary, displayRows }))
  const badPages = [null, -1, '11', 1.5, 2 ** 53].map(count => ({ ...page, items: [{ ...page.items[0], count }] }))
  badPages.push({ ...page, items: [{ ...page.items[0], gameDownloadBlock: 'false' }] })
  badPages.push({ ...first, items: [...rows, null] }, { ...first, next: '51' }, { ...page, next: -1 })
  const values = [...badSummaries, ...badPages, first]
  const { client } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event } = windowFor(client)
  // 展示行数不同于原始条目数，两者都要求安全整数。
  for (const _ of badSummaries) assert.equal((await cache(event, 'cacheSummary', scanId)).error, 'DOWNLOAD_INVALID_REPLY')
  for (const _ of badPages) assert.equal((await cache(event, 'cachePage', scanId, 0)).error, 'DOWNLOAD_INVALID_REPLY')
  assert.deepEqual(await cache(event, 'cachePage', scanId, 0), { value: first })
})

test('缓存 IPC 仅在缓存通道按代表编号读取成员，并保留宿主的资格检查', async t => {
  // 成员编号不连续且分配量超出 JS 精确整数范围，两者都应原样传回窗口。
  const items = Array.from({ length: 51 }, (_, index) => ({ id: String(index * 2), allocated: '9007199254740993' }))
  const first = { items: items.slice(0, 50), next: 50 }
  const tail = { items: items.slice(50), next: null }
  const inactive = { error: '缓存操作已过期，请重新扫描', errorCode: 'CACHE_SCAN_EXPIRED' }
  const ineligible = { error: '扫描条目不是可选的合并行' }
  const replies = [{ value: first }, { value: tail }, inactive, ineligible]
  const { client, requests } = await fixture(t, { reply: stream => stream.end(JSON.stringify(replies.shift()) + '\n') })
  const { cache, event, call } = windowFor(client)
  const cursor = { id: '0', offset: 0 }
  // 文件路径、原始数值类型和尾随参数均不能进入宿主。
  const invalid = [null, [], '0', { id: '0' }, { offset: 0 }, { ...cursor, path: '/tmp/cache' },
    ...[0, '../0', '01', '0\n', '18446744073709551616'].map(id => ({ ...cursor, id })),
    ...[-1, '0', 1.5, 2 ** 53].map(offset => ({ ...cursor, offset }))]
  assert.equal(await cache(event, 'cacheMembers', scanId), null)
  assert.equal(await cache(event, 'cacheMembers', scanId, cursor, '/tmp/cache'), null)
  assert.equal(await cache(event, 'cacheMembers', '../scan', cursor), null)
  assert.equal(await cache({ ...event, senderFrame: {} }, 'cacheMembers', scanId, cursor), null)
  assert.equal(await call('cacheMembers', scanId, cursor), null)
  for (const value of invalid) assert.equal(await cache(event, 'cacheMembers', scanId, value), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await cache(event, 'cacheMembers', scanId, cursor), { value: first })
  assert.deepEqual(await cache(event, 'cacheMembers', scanId, { ...cursor, offset: 50 }), { value: tail })
  // 合法格式不代表获得授权：旧扫描号或不属于合并行的编号仍交给宿主拒绝。
  assert.deepEqual(await cache(event, 'cacheMembers', '12-abc-2', cursor), inactive)
  assert.deepEqual(await cache(event, 'cacheMembers', scanId, { ...cursor, id: '2' }), ineligible)
  assert.deepEqual(requests, [{ op: 'cacheMembers', scanId, cursor },
    { op: 'cacheMembers', scanId, cursor: { id: '0', offset: 50 } },
    { op: 'cacheMembers', scanId: '12-abc-2', cursor },
    { op: 'cacheMembers', scanId, cursor: { id: '2', offset: 0 } }])
})

test('缓存 IPC 拒绝失真的成员编号、泄露路径的回执和越界分页', async t => {
  const member = { id: '0', allocated: '0' }
  const items = Array.from({ length: 50 }, (_, index) => ({ ...member, id: String(index) }))
  // 不让未知字段随页对象或叶对象漏进渲染器，尤其是宿主文件路径。
  const values = [
    { items: [...items, { ...member, id: null }], next: null },
    { items, next: -1 }, { items: [member], next: '51' }, { items: [], next: null, path: '/tmp' },
    ...[{ ...member, path: '/tmp' }, { ...member, id: '18446744073709551616' }, { ...member, id: '00' },
      { ...member, id: 0 }, { ...member, allocated: 0 }].map(item => ({ items: [item], next: null })),
  ]
  const { client } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event } = windowFor(client)
  // 成员页只允许两项字段，不能夹带额外路径。
  for (const _ of [...values]) {
    assert.equal((await cache(event, 'cacheMembers', scanId, { id: '0', offset: 50 })).error, 'DOWNLOAD_INVALID_REPLY')
  }
})

test('后台查询无参，容量原因和触发来源按文本数组透传', async t => {
  const idle = { enabled: false, phase: 'idle', operationId: null, scanId: null, cleanId: null, triggers: [], issue: null }
  const operationId = '12-abc-2'
  const complete = { ...idle, enabled: true, phase: 'complete', operationId, scanId, triggers: ['startup', 'game_install'] }
  const cleaning = { ...complete, phase: 'cleaning', scanId: null, cleanId: operationId }
  const values = [idle, complete, cleaning, { ...cleaning, cleanId: 1 }, { ...complete, scanId: [] }, { ...complete, triggers: [null] },
    { ...complete, phase: false }, { ...summary, capacity: { ...summary.capacity, over: 7 } },
    { ...summary, capacity: { ...summary.capacity, reasons: [[]] } }]
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event, call } = windowFor(client)
  // 停在空闲态只说明没有后台扫描；额外参数和非缓存通道不能代为启动操作。
  assert.equal(await cache(event, 'cacheAutoStatus', {}), null)
  assert.equal(await cache({ ...event, senderFrame: {} }, 'cacheAutoStatus'), null)
  assert.equal(await call('cacheAutoStatus'), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await cache(event, 'cacheAutoStatus'), { value: idle })
  assert.deepEqual(await cache(event, 'cacheAutoStatus'), { value: complete })
  assert.deepEqual(await cache(event, 'cacheAutoStatus'), { value: cleaning })
  // 状态关联交给宿主，传输层拒绝破损的枚举类型和容量。
  for (let index = 0; index < 4; index++) assert.equal((await cache(event, 'cacheAutoStatus')).error, 'DOWNLOAD_INVALID_REPLY')
  for (let index = 0; index < 2; index++) assert.equal((await cache(event, 'cacheSummary', scanId)).error, 'DOWNLOAD_INVALID_REPLY')
  assert.deepEqual(requests.slice(0, 7), Array(7).fill({ op: 'cacheAutoStatus' }))
})

test('安全清理只提交一个本轮盘点号，进度绑定执行号并携带宿主重扫号', async t => {
  const operationId = '12-abc-2', rescanId = '12-abc-3'
  const progress = { operationId, phase: 'cleaning', total: 3, processed: 1, deleted: 1, skipped: 0, failed: 0,
    issues: [], issueCount: 0, rescanId: null }
  const complete = { ...progress, phase: 'complete', processed: 3, skipped: 1, failed: 1,
    issueCount: 2, issues: ['对象变化', '条目 2：查看错误'], rescanId,
    issueDetails: [null, { id: '2', code: 'CACHE_RECHECK', reason: '查看错误', reasonCode: 'cache.reason.fileIdentityChanged' }] }
  const values = [{ operationId }, progress, complete, { ...complete, operationId: scanId },
    { ...complete, processed: '4' }, { ...complete, rescanId: '/tmp/replacement' }, { ...complete, issueDetails: [false] }]
  const { client, requests } = await fixture(t, { reply: stream => respond(stream, values.shift()) })
  const { cache, event, call } = windowFor(client)
  // 子帧、下载桥和带外部路径或文件列表的调用都不能将清理请求发送给宿主。
  assert.equal(await cache({ ...event, senderFrame: {} }, 'cacheCleanSafe', scanId), null)
  assert.equal(await call('cacheCleanSafe', scanId), null)
  const rejected = [['cacheCleanSafe'], ['cacheCleanSafe', '/tmp/id'], ['cacheCleanSafe', scanId, ['0']],
    ['cacheCleanStatus', operationId, rescanId], ['cacheCleanSelected', scanId, ['0']]]
  for (const args of rejected) assert.equal(await cache(event, ...args), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await cache(event, 'cacheCleanSafe', scanId), { value: { operationId } })
  assert.deepEqual(await cache(event, 'cacheCleanStatus', operationId), { value: progress })
  assert.deepEqual(await cache(event, 'cacheCleanStatus', operationId), { value: complete })
  // 畸形计数和非宿主生成的重扫号都视为回执故障，避免误报操作完成。
  for (let i = 0; i < 4; i++) assert.equal((await cache(event, 'cacheCleanStatus', operationId)).error, 'DOWNLOAD_INVALID_REPLY')
  assert.deepEqual(requests[0], { op: 'cacheCleanSafe', scanId })
  assert.deepEqual(requests.slice(1), Array(6).fill({ op: 'cacheCleanStatus', operationId }))
})

test('预览 IPC 验证范围、分批编号和显式确认，维持宿主的失效语义', async t => {
  const previewId = '12-abc-2', accepted = '12-abc-3', operationId = '12-abc-4'
  const empty = { previewId, projects: 0, items: 0, files: 0, estimated: '0', retained: '0', retainedItems: 0 }
  const filled = { ...empty, previewId: accepted, projects: 1, items: 96, files: 96, retainedItems: 1 }
  const replies = [{ value: empty }, { value: filled }, { error: '清理预览已失效或不属于这次扫描' },
    { error: '清理仍需确认' }, { value: { operationId } }, { value: { ...filled, retainedItems: '97' } }]
  const { client, requests } = await fixture(t, { reply: stream => stream.end(JSON.stringify(replies.shift()) + '\n') })
  const { cache, event } = windowFor(client)
  const batch = Array.from({ length: 96 }, (_, i) => String(0xffffffffffffffffn - BigInt(i)))
  // 正常批量和带诊断信封的总帧都不超过 4 KiB。路径、错误类型和超过上限的列表则不得出站。
  assert.ok(Buffer.byteLength(JSON.stringify({ operationId: 'f'.repeat(36),
    request: { op: 'cachePreviewAdd', previewId, ids: batch } }) + '\n') <= 4096)
  const rejected = [['cachePreview', scanId, 'all'], ['cachePreview', scanId],
    ['cachePreviewAdd', previewId, []], ['cachePreviewAdd', previewId, [...batch, '1']],
    ['cachePreviewAdd', previewId, ['../0']], ['cachePreviewAdd', previewId, ['18446744073709551616']],
    ['cachePreviewAdd', previewId, [0]], ['cachePreviewAdd', previewId, Array(1)],
    ['cacheCleanConfirm', previewId, 'true'], ['cacheCleanConfirm', previewId, true, '/tmp']]
  for (const args of rejected) assert.equal(await cache(event, ...args), null)
  assert.equal(await cache({ ...event, senderFrame: {} }, 'cacheCleanConfirm', previewId, true), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await cache(event, 'cachePreview', scanId, 'selected'), { value: empty })
  assert.deepEqual(await cache(event, 'cachePreviewAdd', previewId, batch), { value: filled })
  // 原生负责拒绝失效编号和缺少确认；桥接不可把任何失败改成清理已排队。
  assert.match((await cache(event, 'cacheCleanConfirm', previewId, true)).error, /预览已失效/)
  assert.match((await cache(event, 'cacheCleanConfirm', accepted, false)).error, /仍需确认/)
  assert.deepEqual(await cache(event, 'cacheCleanConfirm', accepted, true), { value: { operationId } })
  assert.equal((await cache(event, 'cachePreview', scanId, 'allUnused')).error, 'DOWNLOAD_INVALID_REPLY')
  assert.deepEqual(requests.slice(1, 5), [{ op: 'cachePreviewAdd', previewId, ids: batch },
    { op: 'cacheCleanConfirm', previewId, confirmed: true }, { op: 'cacheCleanConfirm', previewId: accepted, confirmed: false },
    { op: 'cacheCleanConfirm', previewId: accepted, confirmed: true }])
})

test('preload 的缓存桥只暴露固定动作并转发原始参数供主进程检查', async () => {
  const calls = []
  const bindings = new Map()
  // 执行实际的沙盒脚本，测试替身仅记录对 Electron API 的调用。
  const electron = {
    contextBridge: { exposeInMainWorld: (name, value) => bindings.set(name, value) },
    ipcRenderer: { invoke: (...args) => calls.push(args) },
  }
  const script = await readFile(new URL('../../../electron/preload.cjs', import.meta.url), 'utf8')
  runInNewContext(script, { require: () => electron, process: { argv: [], sandboxed: true } })
  const bridge = bindings.get('ssmt4Desktop').cache
  const methods = Object.keys(bridge)
  assert.deepEqual(methods.sort(), ['autoStatus', 'cleanConfirm', 'cleanPage', 'cleanSafe', 'cleanStatus', 'members', 'page', 'policy',
    'preview', 'previewAdd', 'savePolicy', 'scan', 'status', 'summary'])
  // 不在 preload 丢弃尾随路径或其他参数，否则主进程无法拒绝不合规调用。
  const cursor = { id: '0', offset: 0 }
  for (const method of methods) assert.ok(bridge[method](scanId, cursor, '/tmp/not-a-request'))
  const expected = methods.map(method => ['ssmt4:cache', 'cache' + method[0].toUpperCase() + method.slice(1), scanId, cursor, '/tmp/not-a-request'])
  assert.deepEqual(calls, expected)
})
