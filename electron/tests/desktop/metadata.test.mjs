import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { test } from 'node:test'
import { startMain } from '../fixtures/main-startup.mjs'

const reportId = 'a'.repeat(64), id = 'c'.repeat(64)
const keptId = '7'.repeat(64), receiptGroup = '8'.repeat(64)
const rebuild = { reportId, items: ['4'.repeat(64)] }
const profileSelection = { reportId, items: ['2'.repeat(64)] }
const rebuildActions = [['rebuild', rebuild], ['rebuild-browser-profile', profileSelection]]

test('隔离档案窗口保留正常能力，仅授权主文档恢复并在重启时重读原生待办', { timeout: 5000 }, async t => {
  const first = { id, kind: 'config-game', key: 'demo', state: 'changed', fields: ['resolution'],
    actions: ['restore', 'accept'], generation: 2, source: 'trusted', receiptState: 'conflict', receiptGroup }
  const kept = { id: keptId, kind: 'download-history-state', key: 'history', state: 'consistent', fields: [],
    actions: ['keep'], generation: 2, source: 'trusted', receiptState: 'conflict', receiptGroup }
  // 冲突清单同时包含可处理项和只能保留的项；后者不能被误当成恢复选项。
  const awaiting = { ...first, id: '9'.repeat(64), key: 'waiting', receiptGroup: '0'.repeat(64), receiptState: 'awaitingCheck', actions: [] }
  const unavailable = { ...first, id: 'a'.repeat(64), key: 'insufficient', receiptGroup: '1'.repeat(64), receiptState: 'unavailable', actions: [] }
  const latest = { id: 'f'.repeat(64), kind: 'config-home-games', key: 'global', state: 'unavailable', fields: [],
    actions: [], generation: 3, source: 'trusted' }
  // 本代不可用时仍可公开上一代候选，但不能把它显示为已经发布。
  const previous = { ...latest, id: 'd'.repeat(64), state: 'changed', fields: ['home_game_selected'],
    source: 'previous', actions: ['restore'] }
  const backup = { ...previous, id: 'e'.repeat(64), source: 'backup' }
  const malformed = { id: '5'.repeat(64), kind: 'config-game', key: 'damaged', state: 'corrupted', fields: [],
    actions: ['restore'], generation: 2, source: 'backup', needsConfiguration: ['provider_token'] }
  const fullBackup = { ...latest, id: '3'.repeat(64), state: 'corrupted', source: 'fullBackup', actions: ['restore'] }
  const previousProfile = { ...previous, id: '6'.repeat(64), kind: 'game_launch_profiles', key: 'demo',
    fields: ['profile.info'], needsConfiguration: ['environment'] }
  const offline = { id: '2'.repeat(64), kind: 'browser-bookmarks', key: '1'.repeat(64), state: 'unavailable',
    fields: [], actions: [], generation: 1, source: 'trusted', reason: 'Chromium 档案须离线核对' }
  const { run, hello, closed, restart, calls, plan } = await startMain(t, { recovery: true, pending: true, metadataItems: [
    { ...first, payload: { private: 42 }, receiptId: 'private', before: 'private', after: 'private' }, kept, awaiting, unavailable,
    latest, backup, { ...previous, trusted: 'b'.repeat(64), payload: { home_game_selected: 'private' }, writtenAt: 1712345000456 },
    { ...fullBackup, payload: 'private-global-settings', witness: '/private/global.bak' },
    { ...malformed, payload: { provider_token: 'private-game-token' } },
    { ...previousProfile, trusted: '2'.repeat(64), databaseCommit: 'private-commit', witness: 'private-db-file',
      payload: { launch: { args: 'private-args', env: [{ value: 'private-token' }], executable: '/private/path' } } },
    { ...offline, payload: { url: 'https://example.org/private' } },
  ] })
  // 在 Electron ready 之前就应选好私有隔离档案，坏库不会影响窗口建立。
  assert.equal(run.paths.get('sessionData'), hello.profile)
  assert.equal(run.window, undefined)
  run.ready.resolve()
  const window = await run.loaded.promise
  const contents = window.webContents
  // 首页、设置和游戏 IPC 都正常；临时档案无权上报原件或推进可信头。
  assert.equal(new URL(contents.mainFrame.url).hash, '')
  assert.equal(window.options.webPreferences.devTools, false)
  assert.ok(window.options.webPreferences.additionalArguments.includes('--ssmt4-metadata-recovery'))
  assert.ok(window.options.webPreferences.additionalArguments.includes('--ssmt4-startup-issue'))
  for (const channel of ['metadata', 'metadata:diagnostic-report', 'game-profile', 'preferences', 'system-dependencies', 'downloads', 'storage']) {
    assert.ok(window.handlers.has(`ssmt4:${channel}`), channel)
  }
  assert.equal(window.handlers.has('ssmt4:browser-storage'), false)
  assert.ok(window.ipcEvents.has('ssmt4:quit'))

  // 同地址的伪子帧以及已导航的主帧都不能调用恢复。
  const invoke = window.handlers.get('ssmt4:metadata')
  assert.equal(invoke({ sender: contents, senderFrame: { url: contents.mainFrame.url } }, 'status'), null)
  assert.equal(invoke({ sender: contents, senderFrame: { url: contents.mainFrame.url } }, 'check-browser-offline'), null)
  for (const [action, selection] of rebuildActions) {
    assert.equal(invoke({ sender: contents, senderFrame: { url: contents.mainFrame.url } }, action, selection), null)
  }
  const page = contents.mainFrame.url
  contents.mainFrame.url = 'https://example.org/'
  assert.equal(await window.invoke('metadata', 'status'), null)
  assert.equal(await window.invoke('metadata', 'check-browser-offline'), null)
  for (const [action, selection] of rebuildActions) assert.equal(await window.invoke('metadata', action, selection), null)
  contents.mainFrame.url = page
  assert.equal(await window.invoke('metadata', 'apply'), null)
  assert.equal(await window.invoke('metadata', 'check-browser-offline', '/tmp/other-profile'), null)
  assert.equal(await window.invoke('metadata', 'history', '/etc/passwd'), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'restore', path: '/tmp/x' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'restore' }, { id, action: 'accept' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id: keptId, action: 'keep', receiptGroup }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id: keptId, action: 'keep' }], receiptGroup }), null)
  // 重建不是逐项还原的方向，也不能接收浏览器模式开关或其他参数。
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'rebuild' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id, action: 'rebuild-browser-profile' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id: previous.id, action: 'previous' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id: previous.id, action: 'restore', source: 'previous' }] }), null)
  const wholeSelection = { reportId, items: [{ id: fullBackup.id, action: 'restore' }] }
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ id: fullBackup.id, action: 'fullBackup' }] }), null)
  assert.equal(await window.invoke('metadata', 'plan', { reportId, items: [{ ...wholeSelection.items[0], source: 'fullBackup' }] }), null)
  for (const [action, selection] of rebuildActions) {
    const invalid = [
      [], [reportId], [selection, '--browser-unavailable'], [{ reportId }], [{ ...selection, reportId: `${reportId}\n` }],
      [{ ...selection, path: '/tmp/db' }], [{ ...selection, origin: 'file://' }], [{ ...selection, items: ['/tmp/object'] }],
      // 重复标识和超长列表分别拒绝；超长样例只含唯一且格式有效的 ID。
      [{ ...selection, items: [{ id, action: 'restore' }] }], [{ ...selection, items: [id, id] }],
      [{ ...selection, items: Array.from({ length: 8193 }, (_, i) => i.toString(16).padStart(64, '0')) }],
    ]
    for (const args of invalid) assert.equal(await window.invoke('metadata', action, ...args), null)
  }
  assert.equal(await window.invoke('metadata', 'rebuild-browser-profile', { reportId, items: [] }), null)
  // 无效恢复请求不能生成原生调用；正常的启动偏好读取应保留。
  assert.equal((await readFile(calls, 'utf8')).trim(), 'ui-preferences')

  // 原生报告含私有载荷；IPC 只保留字段和可显示的历史摘要。
  const status = await window.invoke('metadata', 'check')
  assert.equal(status.value.mode, 'recovery')
  assert.deepEqual(status.value.items, [first, kept, awaiting, unavailable, latest, backup, previous, fullBackup, malformed,
    previousProfile, { ...offline, reason: 'dataRecovery.reason.browserOfflineRequired' }])
  // 离线读数单独返回，保持待办和当前窗口，并仍经过报告的隐私投影。
  const checked = await window.invoke('metadata', 'check-browser-offline')
  assert.deepEqual(checked.value, { outcome: 'partial', report: { ...status.value, reportId: '2'.repeat(64) } })
  await assert.rejects(readFile(restart), { code: 'ENOENT' })
  // 发布进度只说明所选目标及复核状态，不等同于任何一项已写入。
  assert.deepEqual(status.value.planProgress, { scope: 'items', phase: 'publishing', blocker: 'dataRecovery.reason.targetSpaceInsufficient', items: [
    { kind: 'config-game', key: 'demo', verified: true, privateFieldsUnverified: true },
    { kind: 'config-game', key: 'waiting', verified: false },
  ] })
  assert.deepEqual(status.value.rebuild, {
    blocker: null,
    schemaOnly: false,
    items: [
      { id: '4'.repeat(64), kind: 'game_launch_profiles', key: 'demo', game: 'demo', status: 'trusted',
        needsConfiguration: ['arguments'], runtimeRefs: ['Proton: GE-Proton10-3'] },
      { id: '5'.repeat(64), kind: 'installed-game', key: 'demo/job', game: 'demo', status: 'trusted', needsConfiguration: [] },
      { id: '6'.repeat(64), kind: 'game_directory_imports', key: 'demo', game: 'demo', status: 'original',
        needsConfiguration: [], requires: '5'.repeat(64) },
      { kind: 'database', key: 'schema', status: 'trusted', needsConfiguration: [] },
      { kind: 'database', key: '*', status: 'unavailable', needsConfiguration: [], reason: '其余记录无法核验' },
    ],
  })
  // 每个端口独立保留类别，原生项目中的网址和凭据均不出现在投影中。
  assert.deepEqual(status.value.browserProfileRebuild, {
    blocker: null,
    items: [
      { id: '1'.repeat(64), origin: 'file://', kind: 'browser-bookmarks' },
      { id: '2'.repeat(64), origin: 'http://127.0.0.1:4173', kind: 'browser-mod-preferences' },
      { origin: 'http://127.0.0.1:3128', kind: 'browser-bookmarks', reason: '备份损坏' },
      { origin: null, kind: 'browser', reason: '来源无法核验' },
      { id: '3'.repeat(64), origin: 'file://', kind: 'browser-draft', reason: '游戏草稿：demo' },
    ],
  })
  // 历史分页参数和下载任务编号是十进制文本，不能经 Number 舍入。
  const history = await window.invoke('metadata', 'history', '9223372036854775807')
  assert.deepEqual(history.value, {
    rows: [{ kind: 'history', key: 'job', jobId: '9007199254740993', status: 'finished', hidden: true }], nextCursor: null,
  })
  // 过期选择必须返还诊断号，不能被替换成一次成功写入。
  const selection = { reportId, items: [{ id, action: 'restore' }, { id: keptId, action: 'keep' }, { id: previous.id, action: 'restore' }] }
  const stale = await window.invoke('metadata', 'plan', { ...wholeSelection, reportId: 'b'.repeat(64) })
  assert.equal(stale.errorCode, 'METADATA_REPORT_STALE')
  assert.ok(stale.operationId)
  assert.equal(stale.errorParams, undefined)
  const queued = await window.invoke('metadata', 'plan', selection)
  assert.equal(queued.value.pending, true)
  assert.equal(queued.value.planProgress.blocker, undefined)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), selection)
  const whole = await window.invoke('metadata', 'plan', wholeSelection)
  assert.equal(whole.value.pending, true)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), wholeSelection)
  // 仅数据库结构可提交空数组，但是否允许须由真正持有报告的宿主判断。
  const blockedRebuild = await window.invoke('metadata', 'rebuild', { reportId: 'd'.repeat(64), items: [] })
  assert.equal(blockedRebuild.errorCode, 'METADATA_OPERATION_FAILED')
  assert.equal(blockedRebuild.value, undefined)
  const staleRebuild = await window.invoke('metadata', 'rebuild', { ...rebuild, reportId: 'b'.repeat(64) })
  assert.equal(staleRebuild.errorCode, 'METADATA_REPORT_STALE')
  assert.ok(staleRebuild.operationId)
  const saved = await window.invoke('metadata', 'rebuild', rebuild)
  assert.equal(saved.value.pending, true)
  assert.equal(saved.value.rebuiltAt, null)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), rebuild)
  // 稳定错误码与诊断号可公开，错误参数不能把业务网址送回页面。
  const staleProfile = await window.invoke('metadata', 'rebuild-browser-profile', { ...profileSelection, reportId: 'b'.repeat(64) })
  assert.equal(staleProfile.errorCode, 'METADATA_REPORT_STALE')
  assert.ok(staleProfile.operationId)
  assert.equal(staleProfile.errorParams, undefined)
  assert.doesNotMatch(staleProfile.error, /example[.]org/)
  const invalidOrigin = await window.invoke('metadata', 'rebuild-browser-profile', { ...profileSelection, reportId: 'e'.repeat(64) })
  assert.equal(invalidOrigin.errorCode, 'METADATA_OPERATION_FAILED')
  assert.equal(invalidOrigin.value, undefined)
  // 隔离档案窗口只排队；原生发布档案之前不能生成成功时间戳。
  const profile = await window.invoke('metadata', 'rebuild-browser-profile', profileSelection)
  assert.equal(profile.value.pending, true)
  assert.equal(profile.value.browserProfileRebuiltAt, null)
  assert.deepEqual(JSON.parse(await readFile(plan, 'utf8')), profileSelection)
  // 保存待办不等于重启；监督者重启也不能把受限档案标成干净关闭。
  await assert.rejects(readFile(restart), { code: 'ENOENT' })
  const beforeRestart = await window.invoke('metadata', 'restart')
  assert.equal(beforeRestart.value.pending, true)
  assert.deepEqual(beforeRestart.value.planProgress, status.value.planProgress)
  assert.equal(await run.exited.promise, 0)
  assert.equal(await readFile(restart, 'utf8'), 'restart')
  await assert.rejects(readFile(closed), { code: 'ENOENT' })
  assert.ok(run.logged.some(entry => entry.event === 'window_loaded'))
  assert.deepEqual((await readFile(calls, 'utf8')).trim().split('\n'), [
    'ui-preferences',
    'ui-metadata check', 'ui-metadata check-browser-offline', 'ui-metadata history 9223372036854775807',
    'ui-metadata plan', 'ui-metadata plan', 'ui-metadata plan',
    'ui-metadata rebuild', 'ui-metadata rebuild', 'ui-metadata rebuild',
    'ui-metadata rebuild-browser-profile', 'ui-metadata rebuild-browser-profile', 'ui-metadata rebuild-browser-profile',
    'ui-metadata status',
  ])
})
