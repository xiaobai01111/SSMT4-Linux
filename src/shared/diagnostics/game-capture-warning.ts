const counted = 'game.capture.counted'
const unconfirmed = 'game.capture.unconfirmed'

// 只显示协议约定的原因；空计数模板表示该阶段没有可靠的记录数量。
const reasons = {
  collectorDropped: ['game.capture.collectorDropped', counted],
  collectorIncomplete: ['game.capture.collectorIncomplete', null],
  relayDropped: ['game.capture.relayDropped', counted],
  relayRejected: ['game.capture.relayRejected', counted],
  relayUnavailable: ['game.capture.relayUnavailable', null],
  relayTimeout: ['game.capture.relayTimeout', null],
  writerDropped: ['game.capture.writerDropped', counted],
  writerNotAccepted: ['game.capture.writerNotAccepted', counted],
  writerRejected: ['game.capture.writerRejected', counted],
  writerUnavailable: ['game.capture.writerUnavailable', unconfirmed],
  writerTimeout: ['game.capture.writerTimeout', unconfirmed],
  outputIncomplete: ['game.capture.outputIncomplete', null],
  rawOutputTruncated: ['game.capture.rawOutputTruncated', null],
  rawOutputIncomplete: ['game.capture.rawOutputIncomplete', null],
} as const

export type GameCaptureWarning = { kind: keyof typeof reasons, count?: number }
type Translate = (key: string, params?: Record<string, string | number>) => string

function formatReason(warning: GameCaptureWarning, t: Translate) {
  // 运行时仍检查 IPC 值，未知标签和原始错误都不作为文案。
  if (typeof warning?.kind !== 'string' || !Object.hasOwn(reasons, warning.kind)) return ''
  const [key, countedKey] = reasons[warning.kind]
  const reason = t(key)
  // 非正整数或已失去精度的 IPC 值不当作已知数量。
  const count = warning.count ?? 0
  if (countedKey && Number.isSafeInteger(count) && count > 0) {
    return t(countedKey, { reason, n: count })
  }
  return t('game.capture.reason', { reason })
}

// 宿主已合并各阶段的证据，界面仅拼接文案，不再次合计数量。
export function formatGameCaptureWarning(warnings: GameCaptureWarning[] | undefined, t: Translate) {
  if (!Array.isArray(warnings)) return ''
  const detail = warnings.map(warning => formatReason(warning, t)).filter(Boolean).join(' ')
  return detail ? t('game.capture.warning', { detail }) : ''
}
