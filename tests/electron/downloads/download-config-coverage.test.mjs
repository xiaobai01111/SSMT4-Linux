import assert from 'node:assert/strict'
import { readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { bindDownloadConfig } from '../../../electron/ipc/settings.mjs'
import rules from '../../../src/shared/limits.ts'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

const host = fileURLToPath(new URL('../../../target/debug/ssmt4-linux', import.meta.url))
const defaults = {
  ...Object.fromEntries(Object.entries(rules.ranges).map(([name, range]) => [name, range.default])),
  globalBytesPerSecond: rules.globalBytesPerSecond.default, proxy: 'system',
}

// 包装器只隔离 HOME、记录 argv 并提供故障注入，持久化和规则校验均由真实 Rust 助手完成。
const configProgram = `
  test "$1" = ui-download-config
  printf '%s\\n' "$*" >> "$0.calls"
  if [ -f "$0.invalid" ]; then echo '{}'; exit; fi
  if [ "$#" = 2 ] && [ -f "$0.readonly" ]; then
    printf '{"operationId":"%s","level":"ERROR","cause":"配置目录只读"}\\n' "$SSMT4_OPERATION_ID" >&2
    exit 65
  fi
  unset SSMT4_DESKTOP_BUSINESS SSMT4_DESKTOP_PORT
  export HOME="$(dirname "$0")"
  exec "$0.real" "$@"
`

async function downloadConfig(t) {
  const workspace = await nativeWorkspace(t, configProgram)
  await symlink(host, workspace.binary + '.real')
  const view = ipcWindow(), events = []
  // 故障诊断与成功回执都从真实路由生成，可核对关联编号与恢复状态。
  attachDiagnostics(view.contents, { electron: entry => events.push(entry), native: entry => events.push(entry) })
  bindDownloadConfig(view.contents, view.page, workspace)
  return { ...view, ...workspace, events, request: (...args) => view.invoke('ssmt4:download-config', ...args) }
}

test('完整下载快照通过有界正文保存，u64 带宽不经过 JS number', async t => {
  const { request, binary } = await downloadConfig(t)
  const initial = await request()
  assert.deepEqual(initial, defaults)
  const { activeTasks, connections, perFile, networkTimeoutSeconds } = rules.ranges
  const settings = { activeTasks: Math.min(activeTasks.max, connections.max - 1), connections: connections.max,
    perFile: perFile.max, globalBytesPerSecond: rules.globalBytesPerSecond.max, networkTimeoutSeconds: networkTimeoutSeconds.max, proxy: 'http://127.0.0.1:7890' }
  // 相邻限额特意不同，交换字段顺序不能碰巧得到同一份快照。
  const saved = await request(settings)
  const readback = await request()
  assert.deepEqual(saved, settings)
  assert.deepEqual(readback, settings)
  const calls = await readFile(binary + '.calls', 'utf8')
  // 命令行不携带本地代理内容，位置参数旧接口仍由 Rust 的兼容测试覆盖。
  assert.equal(calls, 'ui-download-config\nui-download-config save\nui-download-config\n')
})

test('字段类型、额外参数与未授权来源在 IPC 边界拒绝，不能退化为读取', async t => {
  const { request, binary, handlers, contents } = await downloadConfig(t)
  // u64 一律要求十进制文本，拒绝超宽数据和可能丢失精度的 JSON 数字。
  const invalid = [
    null, [], { activeTasks: 1 }, { ...defaults, extra: true },
    ...[{ proxy: 3 }, { proxy: 'a'.repeat(4097) }, { proxy: '图'.repeat(2048) }, { perFile: 1.5 },
      { globalBytesPerSecond: 20 }, { globalBytesPerSecond: '00' },
      { globalBytesPerSecond: String(BigInt(rules.globalBytesPerSecond.max) + 1n) }].map(change => ({ ...defaults, ...change }))]
  for (const payload of invalid) {
    const reply = await request(payload)
    assert.equal(reply, null)
  }
  const extraArgument = await request(defaults, undefined)
  assert.equal(extraArgument, null)
  // 同一地址也不授权子帧；拒绝路径不能创建助手记录。
  const untrusted = { sender: contents, senderFrame: { url: contents.mainFrame.url } }
  const handle = handlers.get('ssmt4:download-config')
  assert.equal(await handle(untrusted), null)
  await assert.rejects(() => readFile(binary + '.calls'), { code: 'ENOENT' })
})

test('Rust 拒绝越界配额、冲突的并发数与非法代理，整份配置保持不变', async t => {
  const { request, binary, events } = await downloadConfig(t)
  const baseline = { ...defaults, proxy: 'direct', globalBytesPerSecond: '100' }
  assert.deepEqual(await request(baseline), baseline)
  // 每次都额外提交一项有效改动，确保拒绝整笔设置而非只丢弃某一字段。
  const limits = Object.entries(rules.ranges).flatMap(([key, { min, max }]) =>
    [min - 1, max + 1].map(value => ({ [key]: value })))
  const proxies = ['custom', 'http://name:secret@localhost', 'socks://localhost', 'http://test/a',
    'http://test?token=secret', 'http://localhost:0'].map(proxy => ({ proxy }))
  // 超出单项范围与两项相互冲突应独立报告，避免误标合法的单项输入。
  const conflict = { activeTasks: defaults.connections + 1 }
  for (const change of [...limits, conflict, ...proxies]) {
    const reply = await request({ ...defaults, ...change })
    assert.match(reply.error, /任务数和连接上限不一致|网络超时必须|下载代理必须/)
    if (change === conflict) assert.equal(reply.errorCode, 'DOWNLOAD_TASKS_EXCEED_CONNECTIONS')
    assert.equal(reply.operationId, events.at(-1).operationId)
    assert.deepEqual(await request(), baseline)
  }
  // 输入只能出现在匿名管道，既不能在进程参数中出现，也不能留在任何原生诊断中。
  const calls = await readFile(binary + '.calls', 'utf8')
  const log = JSON.stringify(events)
  assert.doesNotMatch(calls + log, /secret|token=|name:/)
  assert.equal(calls.split('ui-download-config save\n').length, limits.length + proxies.length + 3)
})

test('畸形读取快照只显示诊断一次，随后读回有效配置触发恢复', async t => {
  // 轮询收到畸形成功时，不能按空配置继续覆盖磁盘。
  const { request, binary, events } = await downloadConfig(t)
  await writeFile(binary + '.invalid', '').catch(cause => {
    throw new Error('无法写入下载配置故障标记', { cause })
  })
  const bad = await request()
  assert.equal(bad.error, 'DOWNLOAD_CONFIG_READ_FAILED')
  assert.equal(bad.operationId, events[0].operationId)
  const repeated = await request()
  assert.deepEqual(repeated, bad)
  // 移走标记等同于助手修复配置；下一次读取不应保留旧故障状态。
  await rm(binary + '.invalid')
  const recovered = await request()
  assert.deepEqual(recovered, defaults)
  assert.deepEqual(events.map(entry => entry.message), ['桌面操作失败', '桌面操作已恢复'])
})

test('保存时保留原生业务错误，不报告成功也不改写现有配置', async t => {
  // 原生助手用非零退出传递错误；核对发生在下一次独立读取。
  const { request, events, binary } = await downloadConfig(t)
  await writeFile(binary + '.readonly', '').catch(cause => {
    throw new Error('无法写入只读故障标记', { cause })
  })
  const bad = await request({ ...defaults, activeTasks: 2 })
  assert.equal(bad.error, '配置目录只读')
  // 可公开原因与日志共享同一个诊断号，回执不会携带完整命令行。
  assert.deepEqual(events, [{ operationId: bad.operationId, level: 'ERROR', cause: '配置目录只读' }])
  const calls = await readFile(binary + '.calls', 'utf8')
  assert.equal(calls, 'ui-download-config save\n')
  const unchanged = await request()
  assert.deepEqual(unchanged, defaults)
})
