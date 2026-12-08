import assert from 'node:assert/strict'
import { mkdir, readFile, readdir, stat, symlink, unlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { bindPortableSettings } from '../../desktop/portable-settings.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'
import { assertMissing, fixtureIo, readFixtureJson } from '../library/game-runtime-files.mjs'

const channel = 'ssmt4:metadata:portable-settings'
const recoveryCode = 'a'.repeat(64)
const previewToken = 'b'.repeat(64)
const sourceId = '48aea0bc2c9d41f6a2426a198c7cc1a2'
// 假包及验证码来自本轮原生回执，页面只能选取已有文件，不能替换包内容。
const packageText = '{"version":1,"selection":["game_a","game_b"]}'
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
    calls.push(options.properties[0])
    assert.ok(choices.length, '未预期的系统选择器')
    return choices.shift()
  } }
  bindPortableSettings(host.window, host.page, { root, dialog, readOnly })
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
  const { root } = await nativeWorkspace(t, `
case "$*" in
  'ui-metadata portable-export') cat export.reply ;;
  'ui-metadata portable-preview'|'ui-metadata portable-inspect')
    cat > verified.request
    if [ -f refuse ]; then
      printf '{"level":"ERROR","operationId":"%s","cause":"sensitive native data"}\n' "$SSMT4_OPERATION_ID" >&2
      exit 2
    fi
    case "$2" in portable-preview) cat preview.reply ;; *) cat inspect.reply ;; esac ;;
  'ui-metadata portable-restore') cat > restored.request; printf '{"queued":true}' ;;
  *) exit 65 ;;
esac
`)
  // 标记本机原选择与包内选择不同，确认预览没有将两者合并。
  const preview = { ...publicChoices, currentHomeGameIds: ['game_c'], currentHomeGameSelected: 'game_c', previewToken }
  await Promise.all([
    writeReply(join(root, 'export.reply'), { packageText, recoveryCode }),
    writeReply(join(root, 'preview.reply'), preview),
    writeReply(join(root, 'inspect.reply'), publicChoices),
  ])
  return { root, preview }
}

test('只向系统选择的物理目录保存独立文件，取消、拒绝符号链接、不覆盖原件', async t => {
  const { root } = await workspace(t)
  const destination = join(root, 'backup destination'), alias = join(root, 'linked directory')
  // 符号链接指向同一个可写目录，失败必须由目录身份校验触发。
  await fixtureIo(mkdir, destination)
  await fixtureIo(symlink, destination, alias, 'dir')
  const old = 'ssmt4-settings-123.json'
  await fixtureIo(writeFile, join(destination, old), 'keep existing backup')
  const host = bind(root, [cancelled, picked(alias), picked(destination), picked(destination)])
  assert.equal(await host.invoke('export', destination), null)
  const exportSettings = host.handlers.get(channel)
  assert.equal(await exportSettings({ ...host.event, senderFrame: { url: host.page.href } }, 'export'), null)
  // 取消与路径拒绝都不能生成新文件。合法导出则允许在同一目录保存两次。
  assert.equal((await host.outcome('export')).status, 'cancelled')
  assert.equal((await host.outcome('export')).status, 'failed')
  assert.deepEqual(await fixtureIo(readdir, destination), [old])
  const first = await host.outcome('export'), second = await host.outcome('export')
  for (const result of [first, second]) {
    assert.equal(result.status, 'saved')
    // 恢复码交给提示界面，不应成为同目录下备份文件的一部分。
    assert.equal(result.recoveryCode, recoveryCode)
    const path = join(destination, result.filename)
    // 验证系统选中目录下的实际字节与权限，而不只看 IPC 保存结果。
    assert.equal(await fixtureIo(readFile, path, 'utf8'), packageText, '导出文件必须是原生交付的设置包')
    const { mode } = await fixtureIo(stat, path)
    assert.equal(mode & 0o777, 0o600, '导出设置包只能由当前用户读写')
  }
  const backups = await fixtureIo(readdir, destination)
  assert.deepEqual(backups.sort(), [old, first.filename, second.filename].sort())
  assert.equal(await fixtureIo(readFile, join(destination, old), 'utf8'), 'keep existing backup', '再次导出不能覆盖历史备份')
  assert.deepEqual(host.calls, Array(4).fill('openDirectory'))
  assert.deepEqual(host.logs, [])
})

test('读取受限且为系统快照，只向原生回传该快照，过期或跨窗口授权不能排队', async t => {
  const { root, preview } = await workspace(t)
  const selected = join(root, 'selected.json'), alias = join(root, 'alias.json'), large = join(root, 'large.json')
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
  const verifiedRequest = { packageText, recoveryCode }
  assert.deepEqual(await readFixtureJson(verified), verifiedRequest, '原生核验必须收到冻结的设置包与验证码')
  // 核验只生成预览，不能顺带提交还原。
  await assertMissing(restored, readFile)
  const other = bind(root, [])
  assert.equal((await other.outcome('apply', id)).status, 'stale', '预览标识不能跨窗口使用')
  // 主窗口也不能在排队参数里补入文件路径，必须用此前冻结的候选。
  assert.equal(await host.invoke('apply', id, selected), null)
  assert.equal((await host.outcome('apply', id)).status, 'queued')
  assert.deepEqual(await readFixtureJson(restored), { ...verifiedRequest, previewToken }, '还原请求必须包含宿主签发的预览令牌')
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
  const path = join(root, 'package.json')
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
  const path = join(root, 'package.json')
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
