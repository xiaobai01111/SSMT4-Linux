import { helperEnv, helperFailure } from '../shared/helper-error.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { spawn } from 'node:child_process'
import { authorizedFrame, validGameId } from '../shared/ipc.mjs'
import { helperPath } from '../shared/helper.mjs'
import { bindGamePathPicker } from './game-path-picker.mjs'
import { drainGameLog } from '../shared/native-log.mjs'
import { externalBatch } from '../shared/log-wire.mjs'
import { positiveId } from '../downloads/game-directory.mjs'

const failure = '无法访问桌面游戏配置服务。'
const unavailable = { error: failure }
// 旧版资料可包含内嵌图像，保存限额须覆盖 Chromium 原有的本地存储容量。
const profileLimit = 8 * 1024 * 1024
const prefixActions = new Set(['open-prefix', 'backup-prefix', 'rebuild-prefix'])
// 草稿查询不写入游戏配置，也不需要等待其他配置写入。
const inspectionActions = new Set(['preview', 'paths', 'migoto-check'])
// 跨窗口保留已经发出的写入，后来的读取或启动必须等同一游戏的保存完成。
const writes = new Map()
const sessionPhases = new Set(['starting', 'running', 'stopping', 'finishing'])
const isLaunch = action => action === 'launch' || action === 'launch-publisher'
const validToken = token => typeof token === 'string' && token.length === 32 && /^[0-9a-f]{32}$/.test(token)
const helperCaptureFlags = new Set(['collectorIncomplete', 'relayUnavailable', 'relayTimeout', 'outputIncomplete',
  'rawOutputTruncated', 'rawOutputIncomplete'])
const helperCaptureCounts = new Set(['collectorDropped', 'relayDropped', 'relayRejected'])

function helperCaptureWarning({ kind, count }) {
  // 只允许协议内的分类与正计数，不向页面透传额外的助手字段。
  if (helperCaptureFlags.has(kind)) return { kind }
  if (helperCaptureCounts.has(kind) && Number.isSafeInteger(count) && count > 0) return { kind, count }
  if (kind === 'collectorDropped') return { kind }
}

function mergeCaptureWarnings(native, desktop) {
  const warnings = new Map()
  const helper = Array.isArray(native) ? native : []
  for (const value of helper) {
    const warning = helperCaptureWarning(value ?? {})
    if (warning) warnings.set(warning.kind, warning)
  }
  // 两层各自结算事件计数，唯一共有的 relayUnavailable 是不计数的标记。
  for (const warning of desktop) warnings.set(warning.kind, warning)
  return warnings.size ? { captureWarnings: Array.from(warnings.values()) } : {}
}

function validRequest([action, id, payload], count) {
  if (!validGameId(id)) return false
  if (action === 'read' || action === 'launch' || action === 'session') return count === 2
  if (action === 'launch-publisher') return count === 3 && positiveId(payload)
  if (count !== 3 || typeof payload !== 'string') return false
  if (action === 'stop') return validToken(payload)
  if (prefixActions.has(action)) return Buffer.byteLength(payload) < 16 * 1024 && !payload.includes('\0')
  return (action === 'save' || inspectionActions.has(action)) && Buffer.byteLength(payload) <= profileLimit
}

function finishHelper(output, stderr, { code, signal, operationId, desktopWarnings }) {
  let reply, valid = false
  // stdout 在失败时仍可交付日志告警，但不能覆盖非零退出或 stderr 中的业务错误。
  if (output.length <= profileLimit * 2) {
    try { reply = JSON.parse(output); valid = true } catch { /* 截断或提前退出可能没有完整回执。 */ }
  }
  const extra = desktopWarnings && mergeCaptureWarnings(reply?.captureWarnings, desktopWarnings)
  if (code !== 0) {
    const reason = operationId ? helperFailure(stderr, operationId, signal ?? code) : new Error(stderr.trim().slice(0, 2048) || failure)
    throw Object.assign(reason, extra)
  }
  if (!valid || (desktopWarnings && reply?.completed !== true)) {
    throw Object.assign(new Error(failure + ' 助手回执无效。'), extra)
  }
  if (desktopWarnings) {
    delete reply.captureWarnings
    Object.assign(reply, extra)
  }
  return reply
}

function runHelper(root, [action, id, payload], operationId, { writer, screen }) {
  return new Promise((resolve, reject) => {
    const launch = isLaunch(action)
    const env = { ...(operationId ? helperEnv(operationId) : process.env), SSMT4_RUNTIME_NODE: process.execPath }
    // 保留标志只属于这次桌面启动的私有连接，不能继承自桌面环境。
    delete env.SSMT4_GAME_LOG_FD
    // 使用本次桌面的主屏像素，不继承旧会话的值，也不将分辨率持久化到启动资料。
    delete env.SSMT4_GAME_DISPLAY_SIZE
    const display = launch && screen?.getPrimaryDisplay()
    if (display?.detected) {
      const { size, scaleFactor } = display
      env.SSMT4_GAME_DISPLAY_SIZE = `${Math.round(size.width * scaleFactor)}x${Math.round(size.height * scaleFactor)}`
    }
    const stdio = [action === 'session' ? 'ignore' : 'pipe', 'pipe', 'pipe']
    if (launch && writer) {
      env.SSMT4_GAME_LOG_FD = '3'
      stdio.push('pipe')
    }
    // 不经过 shell。游戏助手独立于桌面进程组，关窗不会截断正在运行的游戏和后置脚本。
    const args = ['ui-game-profile', action, id]
    // 发行方入口额外绑定已审阅的安装代次，不接受位置或启动草稿。
    if (action === 'launch-publisher') args.push(payload)
    const child = spawn(helperPath(root), args, {
      cwd: root, detached: launch, env, stdio,
    })
    // 采集不依赖查看器是否打开；所有记录经同一个宿主写者。
    const logs = child.stdio[3] && drainGameLog(child.stdio[3], events => writer.request(externalBatch, { events }))
    let output = '', error = ''
    child.once('error', cause => reject(new Error(failure, { cause })))
    // 文件即使被手动写入大段文本，也不能让主进程累计无限输出。
    child.stdout.setEncoding('utf8').on('data', part => { if (output.length <= profileLimit * 2) output += part })
    child.stderr.setEncoding('utf8').on('data', part => { error = (error + part).slice(-65536) })
    child.once('close', async (code, signal) => {
      const desktopWarnings = await logs
      try {
        resolve(finishHelper(output, error, { code, signal, operationId, desktopWarnings: launch ? desktopWarnings ?? [] : undefined }))
      } catch (cause) { reject(cause) }
    })
    // 助手早于请求结束时可能关闭读端，实际失败由退出回执报告。
    child.stdin?.on('error', () => {})
    child.stdin?.end(action === 'launch-publisher' ? undefined : payload)
  })
}

function ordered(action, id, execute) {
  const prior = writes.get(id) ?? Promise.resolve()
  const result = prior.then(execute, execute)
  if (action !== 'save') return result
  writes.set(id, result)
  return result.finally(() => { if (writes.get(id) === result) writes.delete(id) })
}

export function bindGameProfiles(contents, page, { root, openPath, run = runHelper, ...host }) {
  bindOperation(contents, { page, channel: 'ssmt4:game-profile', denied: unavailable }, (event, ...args) => {
    if (!validRequest(args, args.length)) return unavailable
    const [action, id, payload] = args
    // 会话查询和终止只依赖 Rust 维护的运行状态，不必等待配置写入。
    const checkingSession = action === 'session'
    const inspecting = inspectionActions.has(action) || checkingSession
    let message
    return {
      module: 'game_profile', event: action, code: 'GAME_PROFILE_IPC', gameId: id,
      polling: action === 'read' || inspecting,
      skip: reply => reply === unavailable,
      failure: cause => ({ message: message ?? (cause instanceof Error ? cause.message : failure) }),
      onFailure: (reply, cause) => isLaunch(action) && cause?.captureWarnings
        ? { ...reply, captureWarnings: cause.captureWarnings } : reply,
      run: async operationId => {
        const execute = () => run(root, [action, id, payload], operationId, host)
        const value = await (inspecting || action === 'stop' ? execute() : ordered(action, id, execute))
        if (checkingSession) {
          const valid = value?.phase === 'idle' ? value.token === undefined
            : sessionPhases.has(value?.phase) && validToken(value.token)
          if (!valid) throw new Error('游戏运行状态回执无效。')
        }
        if (action === 'open-prefix') {
          // shell 只接收 Rust 核实过的目录，导航后的旧请求不会打开目录。
          if (!authorizedFrame(contents, page, event)) return unavailable
          const reason = await openPath(value.path)
          if (reason) {
            message = '无法打开前缀目录。'
            throw new Error(reason)
          }
        }
        return { value }
      },
    }
  })
}


export function bindGameSettings(window, page, { dialog, ...profile }) {
  // 文件选择和配置先核对同一个窗体。选择器只返回用户选定的路径。
  bindGamePathPicker(window, page, dialog)
  bindGameProfiles(window.webContents, page, profile)
}
