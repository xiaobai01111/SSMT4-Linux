import assert from 'node:assert/strict'
import { readFile, rm, writeFile } from 'node:fs/promises'
import { test } from 'node:test'
import { bindDownloadConfig } from '../../downloads/download-config.mjs'
import rules from '../../downloads/limits.json' with { type: 'json' }
import { attachDiagnostics } from '../../shared/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'

const defaults = { activeTasks: 2, connections: 12, perFile: 3, globalBytesPerSecond: '0', networkTimeoutSeconds: 30 }
const serializedDefaults = JSON.stringify(defaults)
// 使用独占文件模拟助手持久化，不能把保存回执直接当成下一次读取。
const configProgram = `
  test "$1" = ui-download-config
  printf '%s\\n' "$*" >> "$0.calls"
  # 用真实位置参数重建快照；字段顺序或整数精度错误都会反映在读回值上。
  if [ "$#" = 1 ]; then
    if [ -f "$0.invalid" ]; then echo '{}'; exit; fi
    if [ -f "$0.settings" ]; then cat "$0.settings"; else echo '${serializedDefaults}'; fi
  else
    test "$#:$2" = '7:set'
    if [ "$3" = 3 ]; then
      printf '{"operationId":"%s","level":"ERROR","cause":"配置目录只读"}\\n' "$SSMT4_OPERATION_ID" >&2
      exit 65
    fi
    printf '{"activeTasks":%s,"connections":%s,"perFile":%s,"globalBytesPerSecond":"%s","networkTimeoutSeconds":%s}\\n' \
      "$3" "$4" "$5" "$6" "$7" > "$0.settings"
    cat "$0.settings"
  fi
`

async function downloadConfig(t) {
  const workspace = await nativeWorkspace(t, configProgram)
  const view = ipcWindow(), events = []
  // 故障诊断与成功回执都从真实路由生成，可核对关联编号与恢复状态。
  attachDiagnostics(view.contents, { electron: entry => events.push(entry), native: entry => events.push(entry) })
  bindDownloadConfig(view.contents, view.page, workspace)
  return { ...view, ...workspace, events, request: (...args) => view.invoke('ssmt4:download-config', ...args) }
}

test('完整下载快照按固定位置保存，u64 带宽不经过 JS number', async t => {
  const { request, binary } = await downloadConfig(t)
  const initial = await request()
  assert.deepEqual(initial, defaults)
  const { activeTasks, connections, perFile, networkTimeoutSeconds } = rules.ranges
  const settings = { activeTasks: Math.min(activeTasks.max, connections.max - 1), connections: connections.max,
    perFile: perFile.max, globalBytesPerSecond: rules.globalBytesPerSecond.max, networkTimeoutSeconds: networkTimeoutSeconds.max }
  // 相邻限额特意不同，交换字段顺序不能碰巧得到同一份快照。
  const saved = await request(settings)
  const readback = await request()
  assert.deepEqual(saved, settings)
  assert.deepEqual(readback, settings)
  const calls = await readFile(binary + '.calls', 'utf8')
  const { activeTasks: tasks, connections: total, perFile: file, globalBytesPerSecond: bps, networkTimeoutSeconds: timeout } = settings
  assert.equal(calls, `ui-download-config\nui-download-config set ${tasks} ${total} ${file} ${bps} ${timeout}\nui-download-config\n`)
})

test('错误来源或无效限额不启动助手，也不会退化成读取', async t => {
  // 边界既限制各自范围，也禁止并行任务数大于连接总数。
  const { request, binary, handlers, contents } = await downloadConfig(t)
  const invalid = [null, [], { activeTasks: 1 }, { ...defaults, extra: true },
    ...Object.entries(rules.ranges).flatMap(([key, { min, max }]) => [min - 1, max + 1].map(value => ({ ...defaults, [key]: value }))),
    ...[{ activeTasks: defaults.connections + 1 }, { perFile: 1.5 }, { globalBytesPerSecond: 20 },
      { globalBytesPerSecond: '00' }, { globalBytesPerSecond: String(BigInt(rules.globalBytesPerSecond.max) + 1n) }].map(change => ({ ...defaults, ...change }))]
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

test('畸形读取快照只显示诊断一次，随后读回有效配置触发恢复', async t => {
  // 轮询收到畸形成功时，不能按空配置继续覆盖磁盘。
  const { request, binary, events } = await downloadConfig(t)
  await writeFile(binary + '.invalid', '').catch(cause => {
    throw new Error('无法写入下载配置故障标记', { cause })
  })
  const bad = await request()
  assert.match(bad.error, /^读取下载配置失败。 \[诊断 /)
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
  const bad = await request({ ...defaults, activeTasks: 3 })
  assert.match(bad.error, /^配置目录只读 \[诊断 /)
  // 可公开原因与日志共享同一个诊断号，回执不会携带完整命令行。
  assert.deepEqual(events, [{ operationId: bad.operationId, level: 'ERROR', cause: '配置目录只读' }])
  await assert.rejects(() => readFile(binary + '.settings'), { code: 'ENOENT' })
  const unchanged = await request()
  assert.deepEqual(unchanged, defaults)
})
