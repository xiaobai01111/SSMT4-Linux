import assert from 'node:assert/strict'
import test from 'node:test'
import { translate } from '../../../src/shared/translate.ts'
import { formatGameCaptureWarning, type GameCaptureWarning } from '../../../src/shared/diagnostics/gameCaptureWarning.ts'

const chinese = translate.bind(null, 'zh-CN')
const englishText = translate.bind(null, 'en')

test('一次告警呈现各阶段原因，并区分已知数量与未确认数量', () => {
  // 使用界面实际词典，防止英文模式因缺译文显示中文回退值。
  const warnings: GameCaptureWarning[] = [
    { kind: 'collectorDropped', count: 2 }, { kind: 'collectorIncomplete' },
    { kind: 'relayDropped', count: 3 }, { kind: 'relayRejected', count: 4 },
    { kind: 'relayUnavailable' }, { kind: 'relayTimeout' },
    { kind: 'writerDropped', count: 5 }, { kind: 'writerRejected', count: 6 },
    { kind: 'writerNotAccepted', count: 9 },
    { kind: 'writerUnavailable', count: 7 }, { kind: 'writerTimeout', count: 8 },
    { kind: 'outputIncomplete' },
    // 原始日志报告字节遭截断或保存失败，不把它们显示成行数。
    { kind: 'rawOutputTruncated' }, { kind: 'rawOutputIncomplete' },
  ]
  assert.equal(formatGameCaptureWarning(warnings, englishText), [
    "This game's runtime log may be incomplete.",
    'The collector discarded some log records (known count: 2).',
    'The collector could not confirm that collection finished.',
    'The log relay queue reached its limit and dropped some records (known count: 3).',
    'The log relay rejected some records (known count: 4).',
    'The log relay channel was unavailable or interrupted.',
    'Waiting for the log relay to finish timed out.',
    'The runtime log writer queue was full and dropped some records (known count: 5).',
    'The log writer rejected invalid records (known count: 6).',
    'The unavailable log writer did not accept these records (known count: 9).',
    'The log writer was unavailable (unconfirmed records: 7).',
    'Waiting for the log writer to acknowledge receipt timed out (unconfirmed records: 8).',
    'Standalone log output synchronization was not confirmed.',
    'The raw game logs reached their size limit; excess bytes were not saved.',
    'The raw game logs could not be saved in full.',
  ].join(' '))
})

test('无已知原因时不弹告警，非正整数或无计数阶段不显示数量', () => {
  // 在 IPC 边界传入不符合声明的数据，验证运行时检查能过滤原文和继承属性。
  const received = (value: unknown) => formatGameCaptureWarning(value as GameCaptureWarning[] | undefined, chinese)
  const malformed = [null, '/本地/日志', { kind: '/本地/日志' }, { kind: 'constructor' }]
  for (const warnings of [undefined, [], malformed]) assert.equal(received(warnings), '')
  // 数量不可信时仍保留已知原因，且路径等额外字段不参与文案。
  for (const count of [undefined, 0, -2, 1.5, Infinity, 2 ** 53, '12']) {
    const warnings = [{ kind: 'collectorDropped', count, message: '/本地/日志' }]
    assert.equal(received(warnings), '本次游戏运行日志可能不完整。 采集器丢弃了部分日志记录。')
  }
  // 转发超时的回执只确认阶段故障，不会声称有几条记录受影响。
  assert.equal(formatGameCaptureWarning([{ kind: 'relayTimeout', count: 12 }], chinese),
    '本次游戏运行日志可能不完整。 等待日志转发完成超时。')
})
