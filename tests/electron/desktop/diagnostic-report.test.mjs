import { windowPickers } from '../../../src/windows/pickers.ts'
import assert from 'node:assert/strict'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { bindDiagnosticReport } from '../../../electron/ipc/recovery/transfers.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'
import { assertMissing, fixtureIo, readFixtureJson } from '../library/game-runtime-files.mjs'

const channel = 'ssmt4:metadata:diagnostic-report'
// 文本末尾换行属于发布正文；预览后不能重新编码或读取较新的报告。
const text = JSON.stringify({ schemaVersion: 1, receipt: { status: 'noReceipt' } }, null, 2) + '\n'
const failed = 'METADATA_DIAGNOSTIC_REPORT_FAILED'
const expired = 'METADATA_DIAGNOSTIC_REPORT_EXPIRED'
const cancelled = { canceled: true, filePaths: [] }
const previewPacket = (text, fields) => JSON.stringify({ id: 'PREVIEW_ID', text, receipt: 'noReceipt', ...fields })
const publication = status => JSON.stringify({ status, filename: 'ssmt4-diagnostic-PREVIEW_ID.json' })

function bind(root, choose) {
  const fixture = ipcWindow()
  fixture.contents.isDestroyed = () => false
  // 目录只能由宿主选择器提供，窗口和选择模式都是真实绑定的参数。
  const showOpenDialog = (owner, options) => {
    assert.equal(owner, fixture.window)
    assert.deepEqual(options, { properties: ['openDirectory'] })
    return choose()
  }
  bindDiagnosticReport(fixture.window.webContents, fixture.page, { root, chooseDirectory: windowPickers({ showOpenDialog }, fixture.window).directory })
  return { ...fixture, preview: () => fixture.invoke(channel, 'preview'), save: id => fixture.invoke(channel, 'save', id) }
}

async function workspace(t) {
  const { root } = await nativeWorkspace(t, `
case "$*" in
  'ui-metadata diagnostic-preview')
    cat /proc/sys/kernel/random/uuid > preview.id
    sed "s/PREVIEW_ID/$(cat preview.id)/g" preview.reply ;;
  'ui-metadata diagnostic-save')
    cat > input.json
    # 只有明确未打开目标的回执允许原文档重选。
    if grep -Fq '/missing"' input.json; then
      printf '{"retry":true}'
      exit 0
    fi
    mv input.json request.json
    if [ -f native-error ]; then
      printf '{"level":"ERROR","operationId":"%s","cause":"/privacy/native stderr"}\\n' "$SSMT4_OPERATION_ID" >&2
      exit 1
    fi
    sed "s/PREVIEW_ID/$(cat preview.id)/g" save.reply ;;
  *) exit 65 ;;
esac
`)
  // 原生替身把收到的发布请求单独落盘，方便核对实际交付而非 IPC 摘要。
  const directory = join(root, '私人目录'), request = join(root, 'request.json')
  const selected = { canceled: false, filePaths: [directory] }
  const previewReply = reply => fixtureIo(writeFile, join(root, 'preview.reply'), reply)
  const saveReply = reply => fixtureIo(writeFile, join(root, 'save.reply'), reply)
  await fixtureIo(mkdir, directory)
  await previewReply(previewPacket(text))
  await saveReply(publication('saved'))
  return { root, directory, request, selected, previewReply, saveReply }
}

test('选目录取消不发布；文件名由 Rust 返回，发布只转交原先预览的字节', async t => {
  const { root, directory, request, selected, previewReply } = await workspace(t)
  // 三次选择彼此独立：用户取消、不可打开的目录、有效的物理目录。
  const choices = [cancelled, { canceled: false, filePaths: [join(root, 'missing')] }, selected]
  const host = bind(root, () => choices.shift())
  const respond = host.handlers.get(channel)
  // 同地址的子帧不能预览，主帧也不能把渲染正文交给宿主。
  assert.equal(await respond({ ...host.event, senderFrame: { url: host.contents.mainFrame.url } }, 'preview'), null)
  assert.equal(await host.invoke(channel, 'preview', '外来正文'), null)
  const { value: report } = await host.preview()
  assert.match(report.id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
  assert.equal(report.text, text)
  assert.equal(report.receipt, 'noReceipt')
  assert.equal(await host.invoke(channel, 'save', report.id, directory), null)
  assert.equal(await host.save({ id: report.id, text: '替换正文', directory }), null)
  // 持有有效编号不等于拥有本窗口的选目录授权。
  assert.equal((await bind(root, () => assert.fail('另一窗口不能选目录')).save(report.id)).errorCode, expired)
  assert.deepEqual(await host.save(report.id), { value: { status: 'cancelled' } })
  assert.equal((await host.save(report.id)).errorCode, failed)
  await assertMissing(request, readFile)

  // 原生回执更新不能替换用户已经预览的字节。
  await previewReply(previewPacket('{"version":2}\n'))
  assert.deepEqual(await host.save(report.id), { value: { status: 'saved', filename: `ssmt4-diagnostic-${report.id}.json` } })
  // 窗口桥不再打开目录，目录句柄和发布均在同一个 Rust 进程中完成。
  assert.deepEqual(await readFixtureJson(request), { directory, id: report.id, text },
    '只有系统选择的目录和冻结预览可以进入保存请求')
  assert.equal((await host.save(report.id)).errorCode, expired)
  assert.equal(choices.length, 0)
})

test('并发操作、同一文档路由和完整导航不会许可重复或过期发布', async t => {
  const { root, request, selected } = await workspace(t)
  let modal = Promise.withResolvers(), selections = 0
  const host = bind(root, () => { selections++; return modal.promise })
  // 在途预览不接受第二个请求；之后的新预览废弃前一个编号。
  const preparing = host.preview()
  assert.equal((await host.preview()).errorCode, failed)
  const old = (await preparing).value
  const next = (await host.preview()).value
  assert.notEqual(next.id, old.id)
  assert.equal((await host.save(old.id)).errorCode, expired)
  assert.equal(selections, 0)

  const choosing = host.save(next.id)
  assert.equal((await host.save(next.id)).errorCode, failed)
  assert.equal((await host.preview()).errorCode, failed)
  // 哈希路由没有替换文档，已打开的目录对话框仍可交付取消。
  host.contents.emit('did-start-navigation', { isMainFrame: true, isSameDocument: true })
  host.contents.mainFrame.url = host.page.href + '#/other'
  modal.resolve(cancelled)
  assert.deepEqual(await choosing, { value: { status: 'cancelled' } })

  modal = Promise.withResolvers()
  // 跨文档导航先禁用预览和保存，再丢弃选择器迟到的结果。
  const staleChoice = host.save(next.id)
  host.contents.emit('did-start-navigation', { isMainFrame: true, isSameDocument: false })
  assert.equal(await host.preview(), null)
  assert.equal(await host.save(next.id), null)
  host.contents.emit('did-navigate')
  modal.resolve(selected)
  assert.equal(await staleChoice, null)
  assert.equal((await host.save(next.id)).errorCode, expired)
  assert.equal(selections, 2)
  await assertMissing(request, readFile)

  // 原生只读查询已启动，但重新装载同一 URL 也不能收到旧文档的结果。
  const stalePreview = host.preview()
  host.contents.emit('did-start-navigation', {}, host.page.href, false, true)
  host.contents.emit('did-navigate')
  assert.equal(await stalePreview, null)
  assert.equal((await host.preview()).value.text, text)
})

test('拒绝无效预览和不可信原生回执；无法确认的发布不能用原 id 重试', async t => {
  const { root, selected, previewReply, saveReply } = await workspace(t)
  const host = bind(root, () => selected)
  const events = []
  attachDiagnostics(host.contents, { electron: value => events.push(value), native: value => events.push(value) })
  // 破坏外层编码但留下可识别的 JSON 结构，避免依赖业务字段判断编码错误。
  const invalidUtf8 = Buffer.from(previewPacket('{"key":"~"}\n'))
  invalidUtf8[invalidUtf8.indexOf('~')] = 0xff
  // 中文字符不足以触发字符数上限，UTF-8 字节数仍会超出传输预算。
  const oversized = JSON.stringify({ key: '字'.repeat(22_000) }) + '\n'
  const extra = JSON.stringify({ id: 'PREVIEW_ID', receipt: 'noReceipt', text, log: '/privacy/log' })
  for (const reply of ['原生私有内容', extra, invalidUtf8,
    previewPacket(text, { id: 1 }),
    previewPacket(text, { receipt: 'sensitive-private-value' }),
    previewPacket({}),
    previewPacket(oversized),
  ]) {
    await previewReply(reply)
    assert.equal((await host.preview()).errorCode, failed)
  }
  await previewReply(previewPacket(text))

  // 即使回执无法确认保存，先前请求也可能已发布，不能沿用同一编号重试。
  for (const reply of ['{"status":"unknown"}', '损坏 /privacy/export', '{"status":"saved","path":"/privacy/export"}',
    '{"status":"saved","filename":"/privacy/export"}', '{"retry":true,"extra":1}']) {
    await saveReply(reply)
    const { value: report } = await host.preview()
    assert.equal((await host.save(report.id)).errorCode, expired)
    assert.equal((await host.save(report.id)).errorCode, expired)
  }

  // 同步警告仍然属于已发布状态，文件名不从原生私有路径推断。
  await saveReply(publication('publishedUnsynced'))
  const unsynced = (await host.preview()).value
  assert.deepEqual(await host.save(unsynced.id), {
    value: { status: 'publishedUnsynced', filename: `ssmt4-diagnostic-${unsynced.id}.json` },
  })
  assert.equal((await host.save(unsynced.id)).errorCode, expired)

  await fixtureIo(writeFile, join(root, 'native-error'), '')
  const report = (await host.preview()).value
  const failedNative = await host.save(report.id)
  assert.equal(failedNative.errorCode, expired)
  const evidence = JSON.stringify({ failedNative, events })
  assert.doesNotMatch(evidence, /privacy|私人目录|原生私有内容|损坏/, '失败回执和诊断不得暴露原生私有数据')
})
