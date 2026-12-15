import assert from 'node:assert/strict'
import { writeFileSync } from 'node:fs'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { bindHomeGames, bindResourceCheck } from '../../../electron/ipc/library/resources.mjs'
import { bindVersionCheck } from '../../../electron/ipc/version-check.mjs'
import { bindStorage } from '../../../electron/ipc/storage.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'

// 只替换助手的标准输出；主帧校验、顺序队列和业务日志使用真实绑定。
// 未声明的命令必须失败，避免误发的助手请求通过测试。
const helper = `#!/bin/sh
case "$1:$2" in
  resource-update:desktop-check) echo '{"value":{"sources":[],"local":{}},"log":["WARNING","no_sources","未设置来源"]}';;
  resource-update:desktop-apply) echo '{"expected":true,"value":{"error":"请先检测资源。","errorCode":"RESOURCE_CHECK_REQUIRED"}}';;
  resource-update:games) echo '{"value":[{"id":"demo","name":"示例","revision":"v1","iconPath":"/活动 数据/Game/Demo/icon.png","backgroundPath":"","hasBackground":false}],"log":["DEBUG","catalog_loaded","游戏库登记项：1"]}';;
  ui-version:check) echo '{"report":{"sources":[{"release":{"status":"unavailable"}},{"release":{"status":"prerelease_only","tag":"v1.0.0-alpha"}}]},"pages":[null,null],"log":["INFO","check_finished","已检测 2 个发布来源"]}';;
  ui-preferences:desktop-home-games)
    if test "$3" = add; then
      echo '{"value":{"ids":["demo"],"selected":"demo"},"log":["INFO","dock_add","Dock 配置已保存，现有 1 项"]}'
    else
      echo '{"value":{"ids":["demo"],"selected":"demo"},"log":null}'
    fi;;
  *) exit 1;;
esac
`

async function setup(t, program = helper, send) {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-operations-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  // 设置只影响当前测试进程，结束后还原原始宿主路径。
  const saved = process.env.SSMT4_HOST_BINARY
  const path = join(root, 'helper')
  process.env.SSMT4_HOST_BINARY = path
  t.after(() => {
    if (saved === undefined) delete process.env.SSMT4_HOST_BINARY
    else process.env.SSMT4_HOST_BINARY = saved
  })
  // 助手创建失败是夹具故障，不应当作业务通道的失败回执。
  await writeFile(path, program, { mode: 0o700 }).catch(cause => { throw new Error('无法准备运维测试助手', { cause }) })
  const page = new URL('file:///app/index.html')
  const handlers = new Map()
  const contents = { isDestroyed: () => false, mainFrame: { url: page.href, send }, ipc: { handle: (name, handler) => handlers.set(name, handler) } }
  // 诊断监听只挂到当前窗口，不能接收随后创建的其他窗口的事件。
  const events = [], diagnostics = [], opened = []
  // 两端事件共用一个列表，重复写入原生故障会反映在诊断总数上。
  attachDiagnostics(contents, { electron: entry => diagnostics.push(entry), native: entry => diagnostics.push(entry) })
  const opts = { root, log: (...args) => events.push(args), openRelease: url => opened.push(url) }
  for (const bind of [bindHomeGames, bindResourceCheck, bindVersionCheck, bindStorage]) bind(contents, page, opts)
  // 模拟真正的发起主帧，避免把授权拒绝误当成业务回执。
  const call = (name, ...args) => handlers.get('ssmt4:' + name)({ sender: contents, senderFrame: contents.mainFrame }, ...args)
  return { call, events, root, diagnostics, opened }
}

test('成功的 Dock 写入记录 INFO，缺少发布和资源来源不是基础设施故障', async t => {
  const { call, events, diagnostics, opened } = await setup(t)
  // 无读取登记的写入被拒绝，不应报告成功。高频读取也不写 INFO。
  assert.equal(await call('home-games', 'add', 'demo'), null)
  assert.deepEqual(await call('game-resources'), [{
    id: 'demo', name: '示例', revision: 'v1', iconPath: '/活动 数据/Game/Demo/icon.png', backgroundPath: '', hasBackground: false,
  }])
  await call('home-games')
  await call('home-games', 'add', 'demo')
  await call('resource-check', 'check')
  // 尚无发布属于来源状态，不应分配操作诊断号。
  await call('version-check', 'check')
  assert.deepEqual(events.map(([level, name]) => [level, name]), [
    ['DEBUG', 'catalog_loaded'], ['INFO', 'dock_add'], ['WARNING', 'no_sources'], ['INFO', 'check_finished'],
  ])
  assert.deepEqual(diagnostics, [])
  // 空列表和预发布标签都是信息，不授权从来源序号打开更新页。
  for (const index of [0, 1]) {
    assert.equal((await call('version-check', 'open', index)).errorCode, 'VERSION_CHECK_REQUIRED')
  }
  assert.deepEqual(opened, [])
  const apply = await call('resource-check', 'apply')
  assert.equal(apply.error, '请先检测资源。')
  assert.equal(apply.errorCode, 'RESOURCE_CHECK_REQUIRED')
  assert.deepEqual(diagnostics, [])
})

for (const worktree of [true, false]) {
  test(worktree ? '工作树版本不能授权打开发布页' : '发布版本检测可以授权打开发布页', async t => {
    const page = 'https://releases.example/ssmt4'
    const version = { sources: [{ release: { status: 'update', tag: '2.0.0', page } }] }
    if (worktree) version.worktree = true
    // 两种情况的公开来源都含页面地址，只有独立授权数组能触发外部打开。
    const reply = JSON.stringify({ report: version, pages: worktree ? [] : [page] })
    const { call, opened } = await setup(t, `#!/bin/sh
test "$1:$2" = ui-version:check || exit 1
echo '${reply}'`)
    assert.deepEqual((await call('version-check', 'check')).report, version)
    const result = await call('version-check', 'open', 0)
    if (worktree) {
      assert.equal(result.errorCode, 'VERSION_CHECK_REQUIRED')
      assert.deepEqual(opened, [])
    } else {
      assert.deepEqual(result, { opened: true })
      assert.deepEqual(opened, [page])
    }
  })
}

test('显式在线检测可授权开发版页面；仅重新读取配置就会撤销旧授权', async t => {
  const page = 'https://releases.example/ssmt4'
  const report = { worktree: true, includePrereleases: true, sources: [
    { release: { status: 'update', prerelease: true, tag: '1.1.0-beta.1', page } },
  ] }
  // 工作树读取不自动授权发布，只有显式在线检测产生临时授权。
  const preview = JSON.stringify({ report, pages: [page] })
  const { call, opened } = await setup(t, `#!/bin/sh
case "$1:$2" in
  ui-version:check-preview) echo '${preview}';;
  ui-version:read) echo '{"report":{"worktree":true,"sources":[]},"pages":[]}';;
  *) exit 1;;
esac`)
  // 额外 URL 不能改写检测供应方，页面打开依赖宿主刚交付的回执。
  assert.equal(await call('version-check', 'check-preview', page), null)
  assert.deepEqual((await call('version-check', 'check-preview')).report, report)
  assert.deepEqual(await call('version-check', 'open', 0), { opened: true })
  await call('version-check', 'read')
  assert.equal((await call('version-check', 'open', 0)).errorCode, 'VERSION_CHECK_REQUIRED')
  assert.deepEqual(opened, [page])
})

test('版本通道只按原序号交付后端地址，回执错位或通道失败立即撤权', async t => {
  const url = 'https://releases.example/allowed'
  const { call, opened } = await setup(t, `#!/bin/sh
case "$1:$2" in
  ui-version:check) echo '{"report":{"sources":[{},{}]},"pages":[null,"${url}"]}';;
  ui-version:read) echo '{"report":{"sources":[]},"pages":["${url}"]}';;
  *) exit 1;;
esac`)
  // 非公开的地址槽位即使有效，也不会被一并返回渲染器。
  assert.deepEqual(await call('version-check', 'check'), { report: { sources: [{}, {}] } })
  assert.equal((await call('version-check', 'open', 0)).errorCode, 'VERSION_CHECK_REQUIRED')
  assert.deepEqual(await call('version-check', 'open', 1), { opened: true })
  for (const command of ['read', 'check-preview']) {
    await call('version-check', 'check')
    assert.equal((await call('version-check', command)).errorCode, 'VERSION_OPERATION_FAILED')
    assert.equal((await call('version-check', 'open', 1)).errorCode, 'VERSION_CHECK_REQUIRED')
  }
  assert.deepEqual(opened, [url])
})

test('资源助手退出前交付进度，检测和更新回执保留两种版本', async t => {
  // 助手必须在流式模式启动，否则夹具无法等待页面确认已接到进度。
  const program = `#!/bin/sh
case "$2" in
  desktop-check)
    echo '{"ticket":"frozen","value":{"selected":"repo","local":{"resource":"3","gte":"9007199254740993"},"localGames":{"示例":"1.0.3"},"preview":{"available":true,"remote":{"resource":"1.0.0","gte":"9007199254740992","Game/示例":"1.0.0"}}}}';;
  desktop-apply)
    test "$SSMT4_RESOURCE_PROGRESS" = 1 || exit 1
    test "$(cat)" = frozen || exit 3
    # 进度只允许公开字段，未携带 value 的私有帧也不得传到页面。
    echo '{"total":2,"log":["private"]}'
    echo '{"ticket":"private"}'
    echo '{"current":"resource","ticket":"private"}'
    for delay in $(seq 1 200); do test -f ack && break; sleep 0.01; done
    test -f ack || exit 2
    echo '{"finished":"resource","version":"1.0.0"}'
    echo '{"current":"Game/示例"}'
    echo '{"finished":"Game/示例","version":null}'
    echo '{"value":{"changed":true,"local":{"resource":"1.0.0","gte":"9007199254740993"},"localGames":{"示例":"1.0.0"},"preview":{"games":{"示例":false},"package":{"resources":{"resource":"1.0.0","gte":"9007199254740993"}}}}}';;
esac`
  const events = []
  // 进度到达原发起帧才允许助手退出，单次缓冲输出会触发夹具超时。
  const { root, call } = await setup(t, program, (channel, item) => {
    assert.equal(channel, 'ssmt4:resource-progress')
    events.push(item)
    // 确认文件落盘前，收到的进度已保存在测试结果里。
    if (item.current) writeFileSync(join(root, 'ack'), '')
  })
  const checked = await call('resource-check', 'check')
  assert.deepEqual(checked.local, { resource: '3', gte: '9007199254740993' })
  assert.deepEqual(checked.localGames, { 示例: '1.0.3' })
  assert.deepEqual(checked.preview.remote, { resource: '1.0.0', gte: '9007199254740992', 'Game/示例': '1.0.0' })
  const result = await call('resource-check', 'apply')
  // 超过 JS 安全整数的清单版本在流式回执和最终磁盘快照中仍须完全相同。
  assert.equal(result.changed, true)
  assert.deepEqual(result.local, { resource: '1.0.0', gte: '9007199254740993' })
  assert.deepEqual(result.localGames, { 示例: '1.0.0' })
  assert.deepEqual(result.preview.package.resources, result.local)
  assert.deepEqual(result.preview.games, { 示例: false })
  assert.deepEqual(events, [{ total: 2 }, { current: 'resource' }, { finished: 'resource', version: '1.0.0' },
    { current: 'Game/示例' }, { finished: 'Game/示例', version: null }])
})

test('资源更新失败时只交付助手已核实的状态和本次诊断', async t => {
  const progress = []
  const { call, diagnostics } = await setup(t, `#!/bin/sh
test "$1:$2" = resource-update:desktop-apply || exit 2
echo '{"current":"first"}'
echo '{"ticket":"private","value":{"local":{"first":"2"}}}'
printf '{"operationId":"%s","level":"ERROR","cause":"发布失败"}\\n' "$SSMT4_OPERATION_ID" >&2
exit 1`, (_channel, item) => progress.push(item))
  // 回执先于非零退出，不能被当作成功，私有凭据也不能随故障返回。
  const reply = await call('resource-check', 'apply')
  assert.deepEqual(progress, [{ current: 'first' }])
  const { operationId } = diagnostics[0]
  assert.deepEqual(reply, { local: { first: '2' }, error: '发布失败', operationId })
})

test('资源进度损坏后排空助手，后续读取等待发布结束', async t => {
  const { call, diagnostics } = await setup(t, `#!/bin/sh
case "$2" in
  desktop-apply)
    echo '{private'
    # 后续输出大于管道缓冲，消费端必须继续读取，直到助手交付最后的磁盘状态。
    seq 1 40000 | sed 's/.*/{"current":"demo"}/'
    echo '{"value":{"changed":true}}'
    touch published ;;
  desktop-read)
    test -e published || exit 1
    echo '{"value":{"local":{"demo":"2"}}}' ;;
  *) exit 2 ;;
esac`)
  // 连续提交两个请求，第一次失败不应抢先释放更新期间独占的通道。
  const apply = call('resource-check', 'apply')
  const read = call('resource-check', 'read')
  const failure = await apply
  // 单独核对后续读取和错误，避免把第二次请求失败误认成第一次的诊断。
  assert.equal(failure.errorCode, 'RESOURCE_OPERATION_FAILED')
  assert.doesNotMatch(failure.error, /private/)
  assert.deepEqual(await read, { local: { demo: '2' } })
  assert.deepEqual(diagnostics.map(entry => entry.event), ['apply'])
})

test('资源助手启动失败只记录退出原因，修复后的请求仍可进入通道', async t => {
  // 临时助手可执行但指定不存在的解释器，触发真实启动错误且不会回退到 PATH。
  const { root, call, diagnostics } = await setup(t, '#!/dev/null/missing-interpreter\n')
  const path = join(root, 'helper')
  const failure = await call('resource-check', 'apply')
  assert.equal(failure.errorCode, 'RESOURCE_OPERATION_FAILED')
  assert.match(diagnostics[0].cause, /ENOTDIR/)
  assert.equal(diagnostics[0].cause.includes(path), false)
  // 后续调用必须能重新创建进程，不能复用已拒绝的 Promise。
  await writeFile(path, helper, { mode: 0o700 }).catch(cause => { throw new Error('恢复临时助手失败', { cause }) })
  const result = await call('resource-check', 'apply')
  assert.equal(result.errorCode, 'RESOURCE_CHECK_REQUIRED')
  assert.equal(diagnostics.length, 1)
})

test('图像回执损坏返回编号，版本发布源和存储失败保留可用快照', async t => {
  const { call, diagnostics } = await setup(t, `#!/bin/sh
case "$1:$2" in
  resource-update:game-art) printf private_artwork;;
  ui-version:check) printf '{"report":{"sources":[{"release":{"error":"无效的发布回执 [诊断 %s]"}},{"release":{"status":"current","tag":"v1"}}]},"pages":[null,null],"diagnostic":{"operationId":"%s","level":"ERROR","module":"version_check","event":"check_sources","code":"VERSION_CHECK","message":"程序版本来源检测失败","cause":"无效的发布回执"}}' "$SSMT4_OPERATION_ID" "$SSMT4_OPERATION_ID";;
  ui-storage:) echo '{"active":{"data":"/old","config":"/current","logs":"/log"},"next":{"data":"/new","config":"/current","logs":"/log"},"overrides":{"data":null,"config":null},"pending":true,"error":"目标目录非空：/new","errorCode":"STORAGE_DESTINATION_NOT_EMPTY","errorParams":{"path":"/new"}}';;
  *) exit 1;;
esac`)
  const artwork = await call('game-resources', 'demo', 'icon')
  const { report } = await call('version-check', 'check')
  const { state } = await call('storage', 'read')
  assert.equal(diagnostics.length, 3)
  assert.equal(artwork.operationId, diagnostics[0].operationId)
  // 检查整个图像回执，损坏文件的原始内容不能出现在任何字段中。
  const serializedArtwork = JSON.stringify(artwork)
  assert.doesNotMatch(serializedArtwork, /private_artwork/)
  // 一处发布来源故障只标记该来源，其他来源仍保留状态供页面使用。
  assert.equal(report.sources[0].release.error, `无效的发布回执 [诊断 ${diagnostics[1].operationId}]`)
  assert.equal(report.sources[1].release.status, 'current')
  assert.equal(diagnostics[1].event, 'check_sources')
  assert.equal(diagnostics[1].cause, '无效的发布回执')
  // 迁移报错后下一次操作仍需以旧活动目录为准。
  assert.equal(state.error, '目标目录非空：/new')
  assert.equal(state.operationId, diagnostics[2].operationId)
  assert.equal(state.errorCode, 'STORAGE_DESTINATION_NOT_EMPTY')
  assert.deepEqual(state.errorParams, { path: '/new' })
  assert.equal(state.active.data, '/old')
})

test('原生资源失败使用同一回执编号且只写一次日志', async t => {
  // 原生错误使用调用方给出的诊断号，Electron 不再记录第二条。
  const { call, diagnostics } = await setup(t, `#!/bin/sh
printf '{"operationId":"%s","level":"ERROR","module":"resource-update","event":"desktop-status","code":"NATIVE_HELPER","message":"原生助手操作失败","cause":"资源不可读"}\\n' "$SSMT4_OPERATION_ID" >&2
exit 1
`)
  const failed = await call('resource-check', 'read')
  assert.equal(diagnostics.length, 1)
  assert.equal(diagnostics[0].code, 'NATIVE_HELPER')
  assert.equal(failed.operationId, diagnostics[0].operationId)
  assert.equal(failed.error, '资源不可读')
})

test('存储助手的业务错误保留原生原因、参数和诊断号', async t => {
  const { call, diagnostics } = await setup(t, `#!/bin/sh
printf '{"operationId":"%s","level":"ERROR","module":"ui-storage","event":"cancel","code":"NATIVE_HELPER","message":"原生助手操作失败","cause":"目标目录非空：/new"}\\n' "$SSMT4_OPERATION_ID" >&2
printf '{"kind":"businessError","operationId":"%s","errorCode":"STORAGE_DESTINATION_NOT_EMPTY","errorParams":{"path":"/new"}}\\n' "$SSMT4_OPERATION_ID" >&2
exit 1
`)
  const failure = await call('storage', 'cancel')
  assert.deepEqual(failure, {
    error: '目标目录非空：/new',
    operationId: diagnostics[0].operationId,
    errorCode: 'STORAGE_DESTINATION_NOT_EMPTY',
    errorParams: { path: '/new' },
  })
  assert.equal(diagnostics[0].code, 'NATIVE_HELPER')
})
