import type { UiTranslator } from '../composables/useUiText'
import { createLogger, errorDetails, type LogEntry } from './logging.ts'
import { boundLogFields } from '../shared/logFields.ts'
import { diagnosticEvent, type DiagnosticAction } from '../shared/diagnostics/events.ts'
import { volumeReason } from '../shared/metadataStatus.ts'

type Subject = Pick<LogEntry, 'gameId' | 'taskId' | 'phase'>
// 窗口、原生助手用 UUID；后台缓存批次用有界十六进制操作号。
const idPattern = '(?:[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|[0-9a-f]{1,8}-[0-9a-f]{1,32}-[0-9a-f]{1,16})'
const diagnosticId = new RegExp('^' + idPattern + '(?![\\s\\S])', 'i')
const referencePattern = '\\[(?:诊断|Diagnostic) (' + idPattern + ')\\]'
const inlineReference = new RegExp(referencePattern, 'i')
export const diagnosticSuffix = new RegExp(' ' + referencePattern + '(?![\\s\\S])', 'i')
const polls = new Map<string, { id: string, until: number, cause: string | undefined }>()

// 包装操作和批量详情可以在编号后继续拼接文字；只识别协议约定的完整编号。
export function diagnosticReference(text: string) {
  return inlineReference.exec(text)?.[1]
}

// 带局部错误的成功回执已有宿主诊断，展示时无需再次记账。兼容旧的行尾诊断号。
export function diagnosticText(reason: unknown, t: UiTranslator, label?: string) {
  const report = receivedFailure(reason)
  const error = report?.error ?? ''
  const legacy = diagnosticSuffix.exec(error)
  const text = label ?? (legacy ? error.slice(0, legacy.index) : error)
  const id = report?.operationId
  if (typeof id === 'string' && diagnosticId.test(id)) return text + ' ' + t('dataRecovery.diagnostic', { id })
  return text + (legacy?.[0] ?? '')
}

// 普通 HTTP 的开发页面也可使用 getRandomValues，编号不含路径、账户或页面输入。
function newId() {
  if (typeof crypto.randomUUID === 'function') return crypto.randomUUID()
  const bytes = crypto.getRandomValues(new Uint8Array(16))
  bytes[6] = (bytes[6]! & 15) | 64
  bytes[8] = (bytes[8]! & 63) | 128
  const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('')
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-')
}

function pollKey(action: DiagnosticAction, fields: Subject) {
  return JSON.stringify([action, fields.gameId, fields.taskId, fields.phase])
}

export function pollRecovered(action: DiagnosticAction, fields: Subject = {}) {
  return polls.delete(pollKey(action, fields))
}

function trimPolls() {
  // Map 的插入顺序确定淘汰项，移除的编号仍可查询已落盘的事件。
  if (polls.size > 128) return polls.delete(polls.keys().next().value!)
}

type FailureContext = Subject & { notice: string, polling?: boolean }

type FailureReply = { error: string, operationId?: unknown, errorCode?: unknown }

function failureReply(value: unknown): FailureReply | undefined {
  if (!value || typeof value !== 'object') return
  if (!('error' in value) || typeof value.error !== 'string') return
  return value as FailureReply
}

function receivedFailure(reason: unknown) {
  // 旧桥可能只给已带诊断号的文案；新桥把编号独立送达，Error.cause 保留完整回执。
  if (reason instanceof Error) return failureReply(reason.cause) ?? { error: reason.message }
  if (typeof reason === 'string') return { error: reason }
  return failureReply(reason)
}

export function storageVolumeNotice(reason: unknown) {
  return volumeReason(receivedFailure(reason)?.errorCode)
}

// 这两种回执都表示公开名称已更新；随后读取只能确认当前值，不能补齐持久化保证。
export function configPublicationNotice(reason: unknown) {
  switch (receivedFailure(reason)?.errorCode) {
    case 'CONFIG_PUBLISHED_UNSYNCED': return 'configSave.unsynced'
    case 'METADATA_SAVE_UNPROTECTED': return 'configSave.unprotected'
  }
}

export function configReadOnlyNotice(reason: unknown) {
  if (receivedFailure(reason)?.errorCode === 'CONFIG_READ_ONLY') return 'configSave.readOnly'
}

function hostReference(reply: FailureReply | undefined) {
  if (!reply) return
  const { operationId } = reply
  if (typeof operationId === 'string' && diagnosticId.test(operationId)) return operationId
  return diagnosticReference(reply.error)
}

// 去重以实际原因而非本地化后的提示为准，恢复后相同错误也应生成新编号。
function repeatedFailure(key: string, cause: string | undefined) {
  const prior = polls.get(key)
  if (prior && prior.until > Date.now() && prior.cause === cause) return prior.id
}

// 简单提示只需文本；能提供任务或游戏身份时，同一上下文也携带轮询策略。
export function handledFailure(action: DiagnosticAction, reason: unknown, context: string | FailureContext) {
  const { notice, polling, ...fields } = typeof context === 'string' ? { notice: context } : context
  const reply = receivedFailure(reason)
  const noticeId = diagnosticReference(notice)
  const hostId = hostReference(reply) ?? (reason instanceof Error ? diagnosticReference(reason.message) : undefined)
  if (noticeId && (!hostId || noticeId === hostId)) return notice
  const label = notice.replace(diagnosticSuffix, '')
  if (hostId) return label + ' [诊断 ' + hostId + ']'
  const diagnostic = boundLogFields(errorDetails(failureReply(reason)?.error ?? reason))
  const key = pollKey(action, fields)
  const prior = polling && repeatedFailure(key, diagnostic.cause)
  if (prior) return label + ' [诊断 ' + prior + ']'
  const operationId = newId()
  if (polling) {
    // 键数量及保存时间受限，成功读取会使同一对象的下一次故障立即可见。
    polls.set(key, { id: operationId, cause: diagnostic.cause, until: Date.now() + 60_000 })
    trimPolls()
  }
  const log = createLogger(window.ssmt4Logging, undefined, operationId)
  void log.error({ ...diagnosticEvent(action), ...diagnostic, ...fields, operationId })
  return label + ' [诊断 ' + operationId + ']'
}
