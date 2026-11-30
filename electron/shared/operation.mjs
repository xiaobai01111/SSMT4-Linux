import { randomUUID } from 'node:crypto'
import { localLogLine } from '../../src/shared/log-fields.ts'

// 会话接在窗口上，同一进程内重开窗口或重新建立日志握手不复用旧写者。
const sessions = new WeakMap()
export function attachDiagnostics(contents, writer) {
  sessions.set(contents, { writer, failures: new Map() })
}

function repeated(failures, key, cause) {
  const last = failures.get(key)
  return last?.cause === cause && last.until > Date.now() ? last.id : undefined
}

function remember(failures, key, record) {
  // 页面定时轮询只保留最近的故障；成功读取会立即解除抑制。
  failures.set(key, { ...record, until: Date.now() + 60_000 })
  // 容量已满时淘汰最早的资源键，其他游戏的诊断号仍可复用。
  if (failures.size > 128) return failures.delete(failures.keys().next().value)
}

async function deliver(writer, event, native) {
  try {
    if (native) await writer.native(event)
    else await writer.electron(event)
  } catch {
    // 不能为了重送日志而重跑刚刚失败或已经成功的业务请求。
    const reference = event.operationId ? ' [诊断 ' + event.operationId + ']' : ''
    console.error(localLogLine('ERROR', 'electron.ipc', '桌面操作诊断未能交付' + reference))
  }
}

export function operation(contents, context, polling = false) {
  const session = sessions.get(contents)
  const id = session && randomUUID()
  // 读故障按资源和操作隔离，互不覆盖不同游戏的诊断号。
  const key = JSON.stringify([context.module, context.event, context.taskId, context.gameId])
  const start = performance.now()
  const fields = () => ({ ...context, operationId: id, durationMs: Math.round(performance.now() - start) })
  return {
    id,
    async failure(error, options = {}) {
      const { native, recorded = false, message = error.message } = options
      if (!session) return failureReply(message, undefined, options)
      // 相同的界面文案可能对应不同故障。重试只折叠同一操作的同一技术原因。
      const cause = native?.cause ?? [error.message, error.cause?.code].filter(Boolean).join(' · ')
      const prior = polling && repeated(session.failures, key, cause)
      if (prior) return failureReply(message, prior, options)
      if (polling) remember(session.failures, key, { cause, id })
      const event = native ?? { ...fields(), level: 'ERROR', message: '桌面操作失败', cause, stack: error.stack }
      if (!recorded) await deliver(session.writer, event, Boolean(native))
      return failureReply(message, id, options)
    },
    async success(result, recorded = false) {
      const recovered = session?.failures.delete(key)
      if (recovered) await deliver(session.writer, { ...fields(), level: 'INFO', message: '桌面操作已恢复' }, false)
      if (session && !polling && !recorded) {
        await deliver(session.writer, { ...fields(), level: 'INFO', message: '桌面操作已完成' }, false)
      }
      return result
    },
  }
}

function failureReply(message, operationId, { errorCode, errorParams }) {
  // 已有调用方显示 error 即可复制编号；新调用方可独立处理结构化编号。
  const reply = { error: operationId ? message + ' [诊断 ' + operationId + ']' : message }
  if (operationId) reply.operationId = operationId
  if (errorCode) reply.errorCode = errorCode
  if (errorParams) reply.errorParams = errorParams
  return reply
}
