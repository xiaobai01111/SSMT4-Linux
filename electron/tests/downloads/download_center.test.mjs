import assert from 'node:assert/strict'
import test from 'node:test'
import { fixture, respond, windowFor } from '../fixtures/download-center.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'

test('拒绝非主帧、外部文档和无效参数；不发 RPC', async t => {
  const { client, requests } = await fixture(t, { reply: stream => stream.end('{"error":"unexpected"}\n') })
  const { event, invoke, call, contents } = windowFor(client)
  // 同地址的子帧、其他窗口以及导航离开后的主帧都不能借用这份绑定。
  assert.equal(await invoke({ ...event, senderFrame: { ...event.senderFrame } }, 'cancel', '1'), null)
  assert.equal(await invoke({ ...event, sender: {} }, 'cancel', '1'), null)
  contents.mainFrame.url = 'https://example.test/'
  assert.equal(await call('list', 'active'), null)
  contents.mainFrame.url = 'file:///app/index.html#/settings'
  // 受管路径只由宿主生成；绝对路径或相对的家族/版本组合都不是可提交的附件 ID。
  for (const id of ['../version', '.hidden', 'a/b', '/data/Proton/GE-Proton/v1', 'a\n', 'a'.repeat(129), 7]) {
    assert.equal(await call('enqueue', 'proton', id), null)
  }
  // 数字、非规范字符串与超出 i64 的十进制值不能成为任务号或分页游标。
  for (const id of [null, 1, '', '0', '01', '-1', '1\n', '9223372036854775808']) {
    assert.equal(await call('get', id), null)
    assert.equal(await call('list', 'history', id), null)
  }
  for (const args of [['enqueue', 'game', 'v1'], ['list', 'all'], ['list', 'active', '1', {}], ['remove', '1']]) {
    assert.equal(await call(...args), null)
  }
  assert.deepEqual(requests, [])
})

test('3DMigoto 只按来源和版本入队，回执必须属于同一资源包', async t => {
  const source = 'xxmi-libs', version = 'v1.2.3+rc-1'
  const job = { jobId: '4', kind: 'migoto', releaseId: `${source}:${version}`, phase: 'queued' }
  // 分开构造版本不匹配和种类不匹配的回执，避免两条校验互相掩盖。
  const { client, requests } = await fixture(t, { reply(stream, request) {
    respond(stream, request.version === 'v3' ? { ...job, kind: 'proton', releaseId: `${source}:v3` } : job)
  } })
  const { call, invoke, event } = windowFor(client)
  assert.equal(await invoke({ ...event, senderFrame: {} }, 'enqueueMigoto', source, version), null)
  // 来源和版本各有标识契约，路径、对象或额外的附件地址都不能跨过 IPC。
  for (const args of [['../libs', version], ['XXMI-Libs', version], ['a'.repeat(97), version],
    [source, '../v1'], [source, 'v1/part'], [source, 'v'.repeat(129)], [source, { version }],
    [source, version, 'https://example.com/archive.zip'], [source]]) {
    assert.equal(await call('enqueueMigoto', ...args), null)
  }
  // 通用运行时入队入口不能绕过 3DMigoto 的来源校验。
  assert.equal(await call('enqueue', 'migoto', version), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await call('enqueueMigoto', source, version), { value: job })
  assert.deepEqual(requests[0], { op: 'enqueueMigoto', source, version })
  assert.equal((await call('enqueueMigoto', source, 'v2')).errorCode, 'DOWNLOAD_INVALID_REPLY')
  assert.equal((await call('enqueueMigoto', source, 'v3')).errorCode, 'DOWNLOAD_INVALID_REPLY')
})

test('远程 Mod 回执绑定游戏安装、站点和附件；拒绝错配和任意直链', async t => {
  const game = 'wwmi', task = '9007199254740993', item = 12, file = 42, name = 'Sky'
  const op = 'enqueueRemoteMod', grant = 'nxm://fixture/mods/12/files/42?key=sample'
  // 固定附件号，让最后一次错配回执不能借新请求中的编号伪装成正确任务。
  const { client, requests } = await fixture(t, { reply(stream, request) {
    const releaseId = `${game}:${task}:${request.provider}:${item}:${file}`
    respond(stream, { jobId: '92', kind: 'remoteMod', releaseId, phase: 'queued' })
  } })
  const { call } = windowFor(client)
  for (const args of [[game, task, 'gamebanana', item, file, name, grant], [game, task, 'nexus', item, file, name, 'https://example.com/a.zip'],
    [game, task, 'mirror', item, file, name], [game, task, 'nexus', 0, file, name], [game, '01', 'nexus', item, file, name]]) {
    assert.equal(await call(op, ...args), null)
  }
  assert.deepEqual(requests, [])
  // GameBanana 不携带许可；Nexus 的许可只随本次入队交给宿主。
  for (const provider of ['gamebanana', 'nexus']) {
    const permit = provider === 'nexus' ? [grant] : []
    assert.equal((await call(op, game, task, provider, item, file, name, ...permit)).value.jobId, '92')
    assert.deepEqual(requests.at(-1), { op, game, task, provider, item, file, name, ...(permit.length ? { grant } : {}) })
  }
  assert.equal((await call(op, game, task, 'nexus', item, file + 1, name)).errorCode, 'DOWNLOAD_INVALID_REPLY')
})

test('启动器下载只按安装身份提交，确认独立任务及本地目标', async t => {
  const gameId = 'fixture-game', jobId = '9007199254740993', op = 'enqueueLauncherInstaller'
  const hash = 'ab'.repeat(32), releaseId = `${gameId}:${jobId}:${hash}`
  const job = { jobId: '93', kind: 'launcherInstaller', phase: 'queued', releaseId, destinationPath: '/cache/93/setup.exe' }
  const replies = [job, { ...job, releaseId: `other:${jobId}:${hash}` }, { ...job, jobId }, { ...job, destinationPath: 'setup.exe' }]
  const { client, requests } = await fixture(t, { reply(stream) { respond(stream, replies.shift()) } })
  const { call } = windowFor(client)
  // 页面不能传入下载源、输出路径、摘要或另一个非规范安装号。
  for (const args of [[gameId, '01'], [gameId, jobId, 'https://example.test/setup.exe'], ['../other', jobId]]) {
    assert.equal(await call(op, ...args), null)
  }
  assert.deepEqual(requests, [])
  assert.deepEqual(await call(op, gameId, jobId), { value: job })
  assert.deepEqual(requests[0], { op, gameId, jobId })
  for (let i = 0; i < 3; i++) assert.equal((await call(op, gameId, jobId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
})

test('只有当前主帧能按冻结任务和运行时标识确认向导', async t => {
  const runtimeKey = 'ab'.repeat(32), jobId = '9223372036854775806', gameId = 'fixture-game'
  const details = { jobId, runtimes: [], unavailable: '未找到可执行的本地 Proton', unavailableCode: 'DOWNLOAD_NO_LOCAL_PROTON',
    windowsDir: 'G:\\Fixture', windowsPrefixEntry: 'C:\\Program Files\\Fixture\\Game.exe' }
  const { client, requests } = await fixture(t, {
    reply(stream, request) {
      if (request.op === 'gameStatus') return respond(stream, { gameId, imported: null, importChannels: [''], externalUpdate: null, error: null })
      respond(stream, request.op === 'installerDetails' ? details : { phase: 'queued' })
    },
  })
  const { event, call, invoke } = windowFor(client)
  // 不能用本机目录、另一个窗口给出的对象或多余参数代替发现时的运行时标识。
  const bad = [['confirmInstaller', jobId, '/tmp/proton'], ['installerDetails', '01'],
    ['gameStatus', gameId, '', ''], ['enqueueGame', gameId, 'cn', { url: 'https://example.com' }],
    ['enqueueGame', '../game', '', ''], ['confirmInstaller', jobId, runtimeKey, '/tmp/setup.exe']]
  for (const args of bad) assert.equal(await call(...args), null)
  assert.equal(await invoke({ ...event, senderFrame: {} }, 'confirmInstaller', jobId, runtimeKey), null)
  assert.deepEqual(requests, [])
  // 无渠道是明确的空字符串，不得在桥上偷偷选择第一项或换成默认值。
  await call('gameStatus', gameId)
  await call('enqueueGame', gameId, '', '高清')
  assert.deepEqual(await call('installerDetails', jobId), { value: details })
  await call('confirmInstaller', jobId, runtimeKey)
  assert.deepEqual(requests, [{ op: 'gameStatus', gameId }, { op: 'enqueueGame', gameId, channel: '', quality: '高清' },
    { op: 'installerDetails', jobId }, { op: 'confirmInstaller', jobId, runtimeKey }])
})

test('目录导入保留所选路径、显式渠道与代次；外盘离线仍返回独立登记', async t => {
  const gameId = 'fixture-game', root = '/媒体盘/游戏库 A', channel = 'cn', jobId = '9007199254740993'
  // 外盘离线不影响受管路径；游戏正文的原位置不等于启动器目录。
  const prefix = `/data/Game/${jobId}/Prefix`, bind = 'bindGameDirectory', forget = 'forgetGameDirectory'
  const imported = { jobId, root, gameDir: `/data/Game/${jobId}/Managed`, prefix, entry: '', channel, associated: true,
    state: 'offline', windowsPath: 'Z:\\媒体盘\\游戏库 A', prefixLauncher: false }
  const status = { gameId, imported, importChannels: [channel], externalUpdate: null, error: null }
  const snapshots = ['offline', 'accessDenied', 'unknown', 'ready'].map(state => ({ ...status, imported: { ...imported, state } }))
  const replies = [{ ok: true }, ...snapshots, { ...status, imported: { ...imported, state: 'unrecognized' } },
    { ...status, imported: { ...imported, jobId: Number(jobId) } }, { ok: false }, { ok: true }]
  const { client, requests } = await fixture(t, { reply(stream) { respond(stream, replies.shift()) } })
  const { call, invoke, event } = windowFor(client)
  // 即便知道根路径，子帧也不能登记；故意混用参数检验拦截发生在 RPC 前。
  assert.equal(await invoke({ ...event, senderFrame: {} }, bind, gameId, root, channel, ''), null)
  for (const args of [
    [bind, '../other', root, channel, ''], [bind, gameId, 'relative', channel, ''],
    [bind, gameId, root, channel, '../game.exe'], [bind, gameId, root, channel, '/game.exe'],
    [bind, gameId, root, null, ''], [bind, gameId, root, channel, '', '/replacement'],
    [forget, gameId, Number(jobId)], [forget, gameId, jobId, root],
  ]) assert.equal(await call(...args), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await call(bind, gameId, root, channel, ''), { value: { ok: true } })
  assert.deepEqual(requests[0], { op: bind, gameId, root, channel, entry: '' })
  // 不可访问仍保留登记的所有路径和原任务号；恢复访问后同一关联可重新就绪。
  for (const snapshot of snapshots) assert.deepEqual(await call('gameStatus', gameId), { value: snapshot })
  assert.equal((await call('gameStatus', gameId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  // 只验证坏回执一个字段，确保十进制序号的精度检查没有被其他字段的错误掩盖。
  assert.equal((await call('gameStatus', gameId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  assert.equal((await call(forget, gameId, jobId)).errorCode, 'DOWNLOAD_INVALID_REPLY')
  assert.deepEqual(await call(forget, gameId, jobId), { value: { ok: true } })
  assert.deepEqual(requests.at(-1), { op: forget, gameId, jobId })
})

test('安装状态部分不可读时保留游戏快照，编号属于快照内的故障', async t => {
  const state = { gameId: 'demo', importChannels: [], imported: null, externalUpdate: null, error: '无法读取安装位置' }
  const { client } = await fixture(t, { reply: stream => respond(stream, state) })
  const { contents, call } = windowFor(client)
  const events = []
  attachDiagnostics(contents, { electron: event => events.push(event) })
  const query = () => call('gameStatus', state.gameId)
  const first = await query()
  const id = events[0].operationId
  assert.deepEqual(first, { value: { ...state, operationId: id, error: `${state.error} [诊断 ${id}]` } })
  const repeated = await query()
  assert.deepEqual(repeated, first)
  // 恢复正常时只清除对应游戏的轮询故障，不改变安装目录登记。
  state.error = null
  const recovered = await query()
  assert.deepEqual(recovered, { value: state })
  assert.deepEqual(events.map(event => event.level), ['ERROR', 'INFO'])
})

test('维护操作必须同时绑定游戏和精确安装号，不能传文件路径', async t => {
  const { client, requests } = await fixture(t, { reply(stream) { respond(stream, { phase: 'running' }) } })
  const { invoke, event, call } = windowFor(client)
  const id = '9223372036854775807'
  for (const op of ['uninstallGame', 'verifyGame']) {
    assert.equal(await invoke({ ...event, senderFrame: {} }, op, 'game', id), null)
    for (const args of [['game'], ['../game', id], ['game', 42], ['game', '042'], ['game', id, '/tmp']]) {
      assert.equal(await call(op, ...args), null)
    }
    // 保持十进制字符串身份；特别是卸载不能截为 Number 而删除相邻任务。
    await call(op, 'game', id)
  }
  assert.deepEqual(requests, ['uninstallGame', 'verifyGame'].map(op => ({ op, gameId: 'game', jobId: id })))
})

test('只有无参的主帧清空请求允许空值成功回执', async t => {
  const replies = [{ value: null }, { error: '写入失败' }, { value: {} }, { value: null }]
  const { client, requests } = await fixture(t, { reply(stream) { stream.end(JSON.stringify(replies.shift()) + '\n') } })
  const { invoke, event, call } = windowFor(client)
  // 清空没有范围或任务参数，不能把误传的筛选条件静默提升为全量清空。
  assert.equal(await invoke({ ...event, senderFrame: {} }, 'clearHistory'), null)
  assert.equal(await call('clearHistory', 'history'), null)
  assert.equal(await call('clearHistory', null), null)
  assert.deepEqual(requests, [])
  assert.deepEqual(await call('clearHistory'), { value: null })
  assert.deepEqual(await call('clearHistory'), { error: '写入失败' })
  // object 不能冒充空值成功；反过来，普通查询也不能接受空任务。
  assert.match((await call('clearHistory')).error, /格式无效/)
  assert.match((await call('get', '1')).error, /格式无效/)
  assert.deepEqual(requests, [{ op: 'clearHistory' }, { op: 'clearHistory' }, { op: 'clearHistory' }, { op: 'get', jobId: '1' }])
})

test('历史世代透传十进制文本，不能用缺失或丢精度的数字恢复分页', async t => {
  const base = { items: [], nextCursor: null }, valid = { ...base, historyRevision: '9007199254740993' }
  const values = [valid, base, { ...base, historyRevision: 7 }, { ...base, historyRevision: '01' }, base]
  const { client } = await fixture(t, { reply(stream) { respond(stream, values.shift()) } })
  const { call } = windowFor(client)
  assert.deepEqual(await call('list', 'history'), { value: valid })
  for (let i = 0; i < 3; i++) assert.match((await call('list', 'history')).error, /格式无效/)
  // 活动页不是历史快照，不要求它同时读取展示世代。
  assert.deepEqual(await call('list', 'active'), { value: base })
})

test('继承的套接字失效只返回故障，不启动备用宿主', async t => {
  const { client, launches } = await fixture(t)
  const { call } = windowFor(client)
  // 两次独立请求都抵达缺失的套接字，不能将这种故障当作独立启动模式。
  for (const scope of ['active', 'history']) {
    const result = await call('list', scope)
    assert.match(result.error, /无法连接/)
    assert.equal(result.errorCode, 'DOWNLOAD_CONNECT')
  }
  await client.shutdown()
  await assert.rejects(launches, { code: 'ENOENT' })
})

// 使用超出 JS 安全整数范围的真实协议形状，未知总量和解压计数保持 null。
const job = { jobId: '9223372036854775807', kind: 'dxvk', releaseId: 'v2.5+rc-1', name: 'DXVK', phase: 'downloading',
  received: 10, total: null, bytesPerSecond: 7, etaSeconds: null, processedEntries: null, error: null }

test('独立启动共用一个宿主，断开查询与换窗都不取消任务', async t => {
  let interrupt = true
  const { client, requests, launches } = await fixture(t, { direct: true, reply(stream, request) {
    if (request.op === 'get' && interrupt) { interrupt = false; stream.destroy(); return }
    if (request.scope === 'history') return respond(stream, { items: [], nextCursor: null, historyRevision: '0' })
    respond(stream, request.op === 'list' ? { items: [job], nextCursor: job.jobId } : job)
  } })
  const first = windowFor(client)
  // 并发首问共享同一份就绪回执，而不是每个查询启动一份下载器。
  const [added, listed] = await Promise.all([first.call('enqueue', job.kind, job.releaseId), first.call('list', 'active')])
  assert.deepEqual(added, { value: job })
  assert.deepEqual(listed, { value: { items: [job], nextCursor: job.jobId } })
  // 首次 get 未收到完整回执；重建窗口后只能读回原状态，不能推断为终态。
  assert.match((await first.call('get', job.jobId)).error, /不完整/)
  first.contents.emit('destroyed')
  const next = windowFor(client)
  assert.deepEqual(await next.call('get', job.jobId), { value: job })
  assert.deepEqual(requests.map(request => request.op).sort(), ['enqueue', 'get', 'get', 'list'])
  // 同一个大整数任务号必须按字符串原样保留，控制也不能走旧的版本助手。
  for (const op of ['pause', 'resume', 'cancel']) {
    await next.call(op, job.jobId)
    assert.deepEqual(requests.at(-1), { op, jobId: job.jobId })
  }
  assert.deepEqual(await next.call('list', 'history', job.jobId), { value: { items: [], nextCursor: null, historyRevision: '0' } })
  assert.deepEqual(requests.at(-1), { op: 'list', scope: 'history', cursor: job.jobId })
  assert.deepEqual(requests.find(request => request.op === 'enqueue'), { op: 'enqueue', kind: job.kind, releaseId: job.releaseId })
  assert.equal(await launches(), 'download-center-host\n')
  await client.shutdown()
  // shutdown 已等到助手退出；后续合法请求获得关闭诊断而不再启动进程。
  assert.equal(await launches(), 'download-center-host\nclosed\n')
  assert.match((await next.call('get', job.jobId)).error, /关闭/)
})

test('下载协议拒绝空错误和冲突回执，缓存快照过期不记录故障', async t => {
  const expired = { error: '缓存操作已过期，请重新扫描', errorCode: 'CACHE_SCAN_EXPIRED' }
  const replies = [
    { error: '' }, { value: { nextCursor: null } }, { error: '权限故障', value: { items: [], nextCursor: null } },
    { value: { jobId: '2', phase: 'complete' } }, expired,
  ]
  const { client } = await fixture(t, { reply: stream => stream.end(JSON.stringify(replies.shift()) + '\n') })
  const { call, cache, contents, event } = windowFor(client)
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  // 并发格式故障共用一个诊断号，但每个请求仍需收到自己的失败回执。
  const errors = await Promise.all([0, 1, 2].map(() => call('list', 'active')))
  assert.equal(logs.length, 1)
  for (const error of errors) {
    assert.match(error.error, /回执格式无效/)
    assert.equal(error.errorCode, 'DOWNLOAD_INVALID_REPLY')
    assert.equal(error.operationId, logs[0].operationId)
  }
  const wrongJob = await call('get', '1')
  assert.match(wrongJob.error, /回执格式无效/)
  assert.equal(wrongJob.errorCode, 'DOWNLOAD_INVALID_REPLY')
  assert.equal(wrongJob.operationId, logs[1].operationId)
  assert.deepEqual(await cache(event, 'cacheStatus', '12-abc-1'), expired)
  assert.equal(logs.length, 2)
})

test('原生下载错误透传语义标识、参数、原始文案和诊断号', async t => {
  const error = { error: '安装已开始，不能更改此任务。', errorCode: 'DOWNLOAD_INSTALL_STARTED', errorParams: { phase: 'extracting' } }
  const { client } = await fixture(t, { reply: (stream, envelope) => stream.end(JSON.stringify({
    ...error, operationId: envelope.operationId,
  }) + '\n') })
  const { call, contents } = windowFor(client)
  const logs = []
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  const result = await call('cancel', '1')
  assert.match(result.operationId, /^[0-9a-f-]+$/)
  assert.deepEqual(result, { ...error, error: `${error.error} [诊断 ${result.operationId}]`, operationId: result.operationId })
  assert.deepEqual(logs, [])
})
