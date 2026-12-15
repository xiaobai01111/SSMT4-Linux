import assert from 'node:assert/strict'
import test from 'node:test'
import { downloadDraft, parseDownloadDraft, type DownloadDraft } from '../../../src/features/downloads/limitsForm.ts'
import rules from '../../../src/shared/limits.ts'

const snapshot = { activeTasks: 3, connections: 8, perFile: 4, globalBytesPerSecond: '0', networkTimeoutSeconds: 12, proxy: 'system' }
const draft = downloadDraft(snapshot)

function parseRate(rate: string) {
  return parseDownloadDraft({ ...draft, rate })
}

test('共享配置的整数范围可直接用于表单，完整带宽上限保持十进制文本', () => {
  for (const { min, max, default: initial } of Object.values(rules.ranges)) {
    assert.ok([min, max, initial].every(Number.isSafeInteger))
    assert.ok(min <= initial && initial <= max)
  }
  // 单独确认 TOML 的类型，避免先按 JS 浮点数舍入后再转成字符串。
  assert.equal(rules.globalBytesPerSecond.max, ((1n << 64n) - 1n).toString())
  assert.equal(rules.globalBytesPerSecond.default, snapshot.globalBytesPerSecond)
})

test('MiB/s 表示无损往返实际字节上限', () => {
  // 覆盖不整除 MiB 的小值、浮点数会丢失个位的值，以及最大的 u64。
  for (const bytes of ['0', '1', '1048576', '9007199254740993', '18446744073709551615']) {
    const limits = { ...snapshot, globalBytesPerSecond: bytes }
    assert.deepEqual(parseDownloadDraft(downloadDraft(limits)), { limits })
  }
  // 检查显示单位本身，避免两边用同一个错误倍率也能通过往返测试。
  assert.equal(downloadDraft({ ...snapshot, globalBytesPerSecond: '1' }).rate, '0.00000095367431640625')
  assert.equal(downloadDraft({ ...snapshot, globalBytesPerSecond: '18446744073709551615' }).rate, '17592186044415.99999904632568359375')
})

test('普通小数转换为最接近的字节，恰好半个字节向上舍入', () => {
  // 只有明确的零才是不限制；最小舍入点不能退化为浮点数下溢。
  for (const [rate, bytes] of [['0.000', '0'], ['.000000476837158203125', '1'], ['0.1', '104858'], ['1.25', '1310720']] as const) {
    assert.equal(parseRate(rate).limits?.globalBytesPerSecond, bytes)
  }
})

test('无效或超范围的限速不能成为可提交快照', () => {
  // 刚超过上界时即使舍入结果仍在范围内，也应引导用户修改而不是截断。
  const overflow = '17592186044415.999999046325683593750000000000001'
  for (const rate of ['', '.', '-1', 'NaN', '1e2', '0x10', '1,2', '.00000047683715820312499999', overflow, '17592186044416']) {
    assert.equal(parseRate(rate).field, 'rate', rate)
  }
  assert.deepEqual(parseRate(''), { field: 'rate', error: 'download.config.validation.rateFormat' })
  assert.deepEqual(parseRate(overflow), { field: 'rate', error: 'download.config.validation.rateOverflow' })
  assert.deepEqual(parseRate('.00000047683715820312499999'), { field: 'rate', error: 'download.config.validation.rateTooSmall' })
})

test('任务与连接只允许服务支持的整数范围', () => {
  const { activeTasks, connections, perFile } = rules.ranges
  for (const [field, value] of [['activeTasks', String(activeTasks.min - 1)], ['activeTasks', String(activeTasks.max + 1)],
    ['connections', String(connections.max + 1)], ['perFile', String(perFile.max + 1)], ['perFile', '1.5'], ['connections', '']] as const) {
    assert.equal(parseDownloadDraft({ ...draft, [field]: value }).field, field)
  }
  // 合法整数的组合交给 Rust 判定，页面应保留完整草稿。
  assert.deepEqual(parseDownloadDraft({ ...draft, activeTasks: '9' }), { limits: { ...snapshot, activeTasks: 9 } })
  // 单文件上限允许高于全局上限，运行时可用的连接数仍受全局约束。
  const limits = { ...snapshot, activeTasks: activeTasks.min, connections: connections.min, perFile: perFile.max }
  assert.deepEqual(parseDownloadDraft(downloadDraft(limits)), { limits })
  const upper = { ...snapshot, activeTasks: Math.min(activeTasks.max, connections.max), connections: connections.max }
  assert.deepEqual(parseDownloadDraft(downloadDraft(upper)), { limits: upper })
})

test('超时从快照读取，按共享范围整秒提交', () => {
  // 使用两个端点和非默认值，避免读取或保存时悄悄回退到内置默认值。
  const { min, max, default: fallback } = rules.ranges.networkTimeoutSeconds
  for (const seconds of [min, fallback, max]) {
    const limits = { ...snapshot, networkTimeoutSeconds: seconds }
    assert.equal(downloadDraft(limits).networkTimeoutSeconds, String(seconds))
    assert.deepEqual(parseDownloadDraft({ ...draft, networkTimeoutSeconds: String(seconds) }), { limits })
  }
  for (const text of ['', String(min - 1), '-1', String(max + 1), '1.5', '1e2']) {
    assert.equal(parseDownloadDraft({ ...draft, networkTimeoutSeconds: text }).field, 'networkTimeoutSeconds', text)
  }
})

test('代理模式还原和切换时不提交隐藏的地址', () => {
  for (const proxy of ['system', 'direct', 'http://127.0.0.1:7890', 'https://[::1]:8443/']) {
    const limits = { ...snapshot, proxy }
    assert.deepEqual(parseDownloadDraft(downloadDraft(limits)), { limits })
  }
  // 手填地址也不能通过输入模式名绕过地址检查。
  const custom: DownloadDraft = { ...draft, proxyMode: 'custom', proxyAddress: 'http://proxy.invalid:8080' }
  for (const proxyAddress of ['', 'system', 'direct', 'http://a:b@proxy', 'http://x/path', 'https://x?token', 'socks5://x', 'http://x:0']) {
    assert.equal(parseDownloadDraft({ ...custom, proxyAddress }).field, 'proxyAddress')
  }
  assert.deepEqual(parseDownloadDraft({ ...custom, proxyMode: 'system' }), { limits: snapshot })
})
