import { windowPickers } from '../../../src/windows/pickers.ts'
import assert from 'node:assert/strict'
import { mkdir, readFile, symlink, unlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'
import { bindPortableSettings } from '../../../electron/ipc/recovery/transfers.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'
import { assertMissing, fixtureIo, readFixtureJson } from '../library/game-runtime-files.mjs'

const channel = 'ssmt4:metadata:portable-settings'
const recoveryCode = 'a'.repeat(64)
const previewToken = 'b'.repeat(64)
const sourceId = '48aea0bc2c9d41f6a2426a198c7cc1a2'
// 假包及验证码来自本轮原生回执，页面只能选取已有文件，不能替换包内容。
const packageText = 'formatVersion = 1\n\n[fields]\nhome_game_ids = "game_a game_b"\nhome_game_selected = "game_b"\n'
const publicChoices = { sourceId, homeGameIds: ['game_a', 'game_b'], homeGameSelected: 'game_b' }
const cancelled = { canceled: true, filePaths: [] }
const picked = path => ({ canceled: false, filePaths: [path] })

function bind(root, choices, readOnly = false) {
  const host = ipcWindow()
  host.contents.isDestroyed = () => false
  const calls = [], logs = []
  attachDiagnostics(host.contents, { electron: row => logs.push(row), native: row => logs.push(row) })
  // 代替系统目录选择器，保留窗口归属和实际打开模式供断言核对。
  const dialog = { showOpenDialog(window, options) {
    assert.equal(window, host.window)
    // 普通和救援窗口均可选新导出的 TOML 与旧版 JSON。
    if (options.properties[0] === 'openFile') assert.deepEqual(options.filters[0].extensions, ['toml', 'json'])
    calls.push(options.properties[0])
    assert.ok(choices.length, '未预期的系统选择器')
    return choices.shift()
  } }
  bindPortableSettings(host.window.webContents, host.page, { root, chooseSettings: windowPickers(dialog, host.window).settings, readOnly })
  const invoke = (...args) => host.invoke(channel, ...args)
  const outcome = async (action, ...args) => {
    const reply = await invoke(action, ...args)
    assert.ok(reply?.value, `设置移植 ${action} 未返回业务结果`)
    return reply.value
  }
  return { ...host, invoke, outcome, calls, logs }
}

function writeReply(path, reply) {
  return fixtureIo(writeFile, path, JSON.stringify(reply))
}

async function workspace(t) {
  const binary = fileURLToPath(new URL('../../../target/debug/ssmt4-linux', import.meta.url))
  // 只有本机设置状态使用可控回执。文件与路径始终交给实际 Rust 助手验证。
  const { root } = await nativeWorkspace(t, `
case "$*" in
  'ui-metadata portable-select') exec "${binary}" "$@" ;;
  'ui-metadata portable-save') cat > saved.request; cat export.reply ;;
  'ui-metadata portable-verify'|'ui-metadata portable-readonly')
    cat > verified.request
    if [ -f refuse ]; then
      printf '{"level":"ERROR","operationId":"%s","cause":"sensitive native data"}\\n' "$SSMT4_OPERATION_ID" >&2
      exit 2
    fi
    case "$2" in portable-verify) reply=preview.reply ;; *) reply=inspect.reply ;; esac
    jq --slurpfile request verified.request '
      {value: (del(.previewToken) + {status:"preview",id:$request[0].id,canApply:(.previewToken != null),
        currentHomeGameIds, currentHomeGameSelected}),
       confirmation: (if .previewToken then {previewToken,packageText:$request[0].ticket,recoveryCode:$request[0].recoveryCode} else null end)}
    ' "$reply" ;;
  'ui-metadata portable-queue') cat > restored.request; printf '{"value":{"status":"queued"}}' ;;
  *) exit 65 ;;
esac
`)
  // 标记本机原选择与包内选择不同，确认预览没有将两者合并。
  const preview = { ...publicChoices, currentHomeGameIds: ['game_c'], currentHomeGameSelected: 'game_c', previewToken }
  await Promise.all([
    writeReply(join(root, 'export.reply'), { value: { status: 'saved', filename: 'result.toml', recoveryCode } }),
    writeReply(join(root, 'preview.reply'), preview),
    writeReply(join(root, 'inspect.reply'), publicChoices),
  ])
  return { root, preview }
}

test('仅转发系统选择的目录，拒绝页面路径、跨帧提交和取消的选择', async t => {
  const { root } = await workspace(t)
  const host = bind(root, [cancelled, picked(root)])
  assert.equal(await host.invoke('export', root), null)
  const exportSettings = host.handlers.get(channel)
  assert.equal(await exportSettings({ ...host.event, senderFrame: { url: host.page.href } }, 'export'), null)
  // 取消不能提交任何请求，成功时仅回传后端的公开结果。
  assert.equal((await host.outcome('export')).status, 'cancelled')
  await assertMissing(join(root, 'saved.request'), readFile)
  assert.deepEqual(await host.outcome('export'), { status: 'saved', filename: 'result.toml', recoveryCode })
  assert.deepEqual(await readFixtureJson(join(root, 'saved.request')), { path: root })
  assert.deepEqual(host.calls, ['openDirectory', 'openDirectory'])
  assert.deepEqual(host.logs, [])
})

test('读取受限且为系统快照，只向原生回传该快照，过期或跨窗口授权不能排队', async t => {
  const { root, preview } = await workspace(t)
  const selected = join(root, 'selected.toml'), alias = join(root, 'alias.toml'), large = join(root, 'large.toml')
  const verified = join(root, 'verified.request'), restored = join(root, 'restored.request')
  // 两种拒绝都应发生在原生读取前；链接目标本身是合法包。
  await fixtureIo(writeFile, selected, packageText)
  await fixtureIo(symlink, selected, alias)
  await fixtureIo(writeFile, large, Buffer.alloc(16 * 1024 + 1, 65))
  const host = bind(root, [picked(alias), picked(large), picked(selected), picked(selected), picked(selected)])
  assert.equal(await host.invoke('choose', selected), null)
  assert.equal((await host.outcome('choose')).status, 'failed', '不能选取符号链接设置包')
  assert.equal((await host.outcome('choose')).status, 'failed', '不能选取超过预算的设置包')
  await assertMissing(verified, readFile)
  const { id } = await host.outcome('choose')
  assert.equal(await host.invoke('verify', id, recoveryCode, 'renderer package'), null)
  // 文件在选择后改变，核验仍只接受选择时冻结的字节。
  assert.equal((await host.outcome('apply', id)).status, 'stale', '未经核验不能排队')
  await fixtureIo(writeFile, selected, 'package changed after the picker')
  const { previewToken: _token, ...display } = preview
  assert.deepEqual(await host.outcome('verify', id, recoveryCode), { ...display, status: 'preview', canApply: true, id })
  // 核验请求与最终入队使用两种独立格式，页面不能获得任一私有凭据。
  const verifiedRequest = { id, ticket: packageText, recoveryCode }
  assert.deepEqual(await readFixtureJson(verified), verifiedRequest, '原生核验必须收到冻结的设置包与验证码')
  // 核验只生成预览，不能顺带提交还原。
  await assertMissing(restored, readFile)
  const other = bind(root, [])
  assert.equal((await other.outcome('apply', id)).status, 'stale', '预览标识不能跨窗口使用')
  // 主窗口也不能在排队参数里补入文件路径，必须用此前冻结的候选。
  assert.equal(await host.invoke('apply', id, selected), null)
  assert.equal((await host.outcome('apply', id)).status, 'queued')
  assert.deepEqual(await readFixtureJson(restored), { packageText, recoveryCode, previewToken }, '还原请求必须包含宿主签发的预览令牌')
  assert.equal((await host.outcome('apply', id)).status, 'stale', '已提交的预览不能再次排队')

  // 两次预览独立验证显式丢弃和导航撤销，均从已核验状态开始。
  const next = await host.outcome('choose')
  assert.equal((await host.outcome('verify', next.id, recoveryCode)).status, 'preview', '先完成预览再验证丢弃')
  await host.invoke('discard', next.id)
  assert.equal((await host.outcome('apply', next.id)).status, 'stale', '已丢弃的预览不能排队')
  const last = await host.outcome('choose')
  assert.equal((await host.outcome('verify', last.id, recoveryCode)).status, 'preview', '先完成预览再验证导航')
  host.contents.emit('did-start-navigation', { isMainFrame: true, isSameDocument: false })
  host.contents.emit('did-navigate')
  assert.equal((await host.outcome('apply', last.id)).status, 'stale', '新文档不能提交旧文档预览')
})

test('未设置首页可以排队；无法核验本机时仅显示包内信息', async t => {
  const { root, preview } = await workspace(t)
  const path = join(root, 'package.toml')
  const reply = join(root, 'preview.reply')
  const host = bind(root, [picked(path), picked(path)])
  await fixtureIo(writeFile, path, packageText)
  // null 表示没有可信本机快照，不能按有意留空的首页配置处理。
  await writeReply(reply, { ...preview, currentHomeGameIds: null, currentHomeGameSelected: null, previewToken: null })
  const unknown = await host.outcome('choose')
  assert.deepEqual(await host.outcome('verify', unknown.id, recoveryCode), { ...publicChoices, status: 'preview',
    id: unknown.id, currentHomeGameIds: null, currentHomeGameSelected: null, canApply: false })
  assert.equal((await host.outcome('apply', unknown.id)).status, 'stale')
  await assertMissing(join(root, 'restored.request'), readFile)

  // 已核验的空清单仍有宿主令牌，因此可以成为排队基准。
  await writeReply(reply, { ...preview, currentHomeGameIds: [], currentHomeGameSelected: null })
  const fresh = await host.outcome('choose')
  assert.deepEqual(await host.outcome('verify', fresh.id, recoveryCode), { ...publicChoices, status: 'preview',
    id: fresh.id, currentHomeGameIds: [], currentHomeGameSelected: null, canApply: true })
  assert.equal((await host.outcome('apply', fresh.id)).status, 'queued')
  assert.deepEqual(await readFixtureJson(join(root, 'restored.request')), { packageText, recoveryCode, previewToken })
})

test('独立救援仅验证；原生错误、验证码和路径不会进入回执或日志', async t => {
  const { root } = await workspace(t)
  const path = join(root, 'package.toml')
  const refuse = join(root, 'refuse')
  await fixtureIo(writeFile, path, packageText)
  await fixtureIo(writeFile, refuse, '')
  // 发生原生错误后仍用同一个选择重试；重新打开选择器会掩盖恢复路径。
  const host = bind(root, [picked(path)], true)
  const { id } = await host.outcome('choose')
  assert.equal(await host.invoke('export'), null)
  assert.equal(await host.invoke('apply', id), null)
  assert.deepEqual(await host.outcome('verify', id, recoveryCode), { status: 'failed' })
  await fixtureIo(unlink, refuse)
  // 救援窗口验证成功只展示包内摘要，不能消费验证码排队写入。
  assert.deepEqual(await host.outcome('verify', id, recoveryCode), { ...publicChoices, status: 'preview', id,
    canApply: false, currentHomeGameIds: null, currentHomeGameSelected: null })
  // 原生错误正文、包路径和验证码不应由日志通道旁路泄露。
  assert.deepEqual(host.calls, ['openFile'])
  assert.deepEqual(host.logs, [])
  await assertMissing(join(root, 'restored.request'), readFile)
})

test('救援窗口缺少绝对宿主路径时不能借用安装目录中的助手', async t => {
  const { root } = await workspace(t)
  const packageFile = join(root, 'selection.json')
  const binary = process.env.SSMT4_HOST_BINARY
  // 布置可执行的后备助手，并先验证普通窗口能用它，排除测试环境自身无法选包。
  await fixtureIo(writeFile, packageFile, '{"version":1,"selection":["game_a","game_b"]}')
  await fixtureIo(mkdir, join(root, 'bin'))
  await fixtureIo(symlink, binary, join(root, 'bin', 'ssmt4-linux'))
  delete process.env.SSMT4_HOST_BINARY
  const normal = bind(root, [picked(packageFile)])
  assert.equal((await normal.outcome('choose')).status, 'selected')
  const rescue = bind(root, [picked(packageFile), picked(packageFile), picked(packageFile)], true)
  assert.equal((await rescue.outcome('choose')).status, 'failed')
  process.env.SSMT4_HOST_BINARY = './ssmt4-linux'
  assert.equal((await rescue.outcome('choose')).status, 'failed')
  // 恢复真实宿主授权后，同一个救援窗口仍可重新选包。
  process.env.SSMT4_HOST_BINARY = binary
  assert.equal((await rescue.outcome('choose')).status, 'selected')
  assert.deepEqual(rescue.logs, [])
})
