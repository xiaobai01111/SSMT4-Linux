import { execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { isAbsolute, join } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { executeNative } from '../shared/helper-error.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

// IPC 选择只识别发布过的角色 ID；不能自行指定归档文件、SQL 或本地路径。
const identifier = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
const plain = value => value != null && Object.getPrototypeOf(value) === Object.prototype
const exact = (value, keys) => plain(value) && Object.keys(value).length === keys.length
  && keys.every(key => Object.hasOwn(value, key))
const rebuildStatuses = ['trusted', 'original', 'unavailable', 'archive']
const observesBrowser = ['check', 'plan', 'rebuild']

// 这份回执先于 Chromium 就绪，档案无效时必须拒绝启动，不能回落到默认档案。
function handshake(raw) {
  const value = JSON.parse(raw)
  if (!uuid.test(value?.sessionId ?? '') || !['normal', 'recovery'].includes(value.mode)
      || typeof value.profile !== 'string' || !isAbsolute(value.profile)
      || typeof value.needsAttention !== 'boolean' || typeof value.resourceMissing !== 'boolean'
      || (value.reason != null && typeof value.reason !== 'string')) throw new Error('元数据会话回执无效')
  return value
}

export function openMetadataSession(root, onLost) {
  const env = process.env
  // 托管模式由 Rust 持有租约。Electron 只能用当前会话 ID 确认已封存。
  if (env.SSMT4_METADATA_HANDSHAKE !== undefined) {
    const state = handshake(env.SSMT4_METADATA_HANDSHAKE)
    const marker = env.SSMT4_METADATA_CLOSED_FILE
    if (!marker || !isAbsolute(marker)) throw new Error('托管会话缺少关闭回执路径')
    return { ...state, close: async clean => { if (clean) writeFileSync(marker, state.sessionId, { flag: 'wx', mode: 0o600 }) } }
  }

  // Chromium 就绪前必须设置档案。只同步等候原生首帧，stdin 仍由本进程持有至关闭。
  const directory = mkdtempSync(join(tmpdir(), 'ssmt4-electron-'))
  const fifo = join(directory, 'ready')
  // FIFO 位于私有暂存内，仅用于首帧；后续关闭确认通过独立的 stdin 传递。
  let child, closing = false
  try {
    // 脚本参数保持分离，即使宿主路径包含空格，也不会被 shell 当成指令解析。
    execFileSync('mkfifo', ['-m', '600', '--', fifo])
    child = spawn('/bin/sh', ['-c', 'exec "$1" metadata-session > "$2"', 'ssmt4-metadata', helperPath(root), fifo], {
      cwd: root, env, detached: true, stdio: ['pipe', 'ignore', 'inherit'],
    })
    child.on('error', () => {})
    child.stdin.on('error', () => {})
    // 启动失败由首帧读取报告；助手意外离开则由关闭事件触发本轮退出。
    const finished = new Promise(resolve => child.once('close', code => {
      resolve(code)
      if (!closing) onLost(new Error('原生元数据会话意外结束'))
    }))
    const first = execFileSync('head', ['-n', '1', '--', fifo], {
      encoding: 'utf8', maxBuffer: 65536, timeout: 60_000,
    })
    if (!first.endsWith('\n')) throw new Error('原生元数据会话没有回执')
    const state = handshake(first)
    return { ...state, async close(clean) {
      // EOF 表示中断，只有完整经过页面、下载及日志屏障才发送 closed。
      closing = true
      child.stdin.end(clean ? 'closed\n' : undefined)
      if (await finished !== 0) throw new Error('原生元数据会话未正常关闭')
    } }
  } catch (error) {
    // 没有可靠首帧时不能让直启助手继续持有布局租约。
    closing = true
    child?.stdin.destroy()
    child?.kill()
    throw error
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

function validSelection(value) {
  if (!exact(value, ['reportId', 'items']) || !identifier(value.reportId)
      || !Array.isArray(value.items) || !value.items.length || value.items.length > 8192) return false
  // 列表顺序作为用户选择送交宿主；重复角色不是两次变更，直接拒绝。
  const seen = new Set()
  for (const item of value.items) {
    if (!exact(item, ['id', 'action']) || !identifier(item.id) || !['restore', 'accept'].includes(item.action)
        || seen.has(item.id)) return false
    seen.add(item.id)
  }
  return true
}

function command(args) {
  const [action, value] = args
  if (args.length === 1 && ['status', 'check', 'cancel', 'restart', 'history'].includes(action)) return [action]
  if (args.length !== 2) return null
  // 游标保持十进制字符串，避免 JS 对 i64 边界附近的任务号舍入。
  if (action === 'history' && typeof value === 'string' && /^[1-9][0-9]{0,18}$/.test(value)
      && (value.length < 19 || value <= '9223372036854775807')) return [action, value]
  if (action === 'rebuild' && identifier(value)) return [action]
  if (action === 'plan' && validSelection(value)) return [action]
  return null
}

// 只把展示字段投影到页面，原生回执中的恢复内容不得经普通 IPC 透传。
function fields(value, keys, arrays = []) {
  if (!plain(value)) throw new Error('元数据回执格式无效')
  return Object.fromEntries(keys.split(' ').filter(key => Object.hasOwn(value, key)).map(key => {
    const field = value[key]
    if (field === null || ['string', 'number', 'boolean'].includes(typeof field)) return [key, field]
    if (arrays.includes(key) && Array.isArray(field) && field.every(item => typeof item === 'string')) return [key, field]
    throw new Error('元数据回执格式无效')
  }))
}

function rebuildPreview(value) {
  if (!plain(value) || !Array.isArray(value.items) || (value.blocker !== null && typeof value.blocker !== 'string')) {
    throw new Error('元数据重建预览格式无效')
  }
  // 只保留角色和分类；源库的列值与定位信息不会送到渲染端。
  const items = value.items.map(item => {
    if (!plain(item)) throw new Error('元数据重建项目格式无效')
    const { kind, key, status, needsConfiguration } = item
    if (typeof kind !== 'string' || typeof key !== 'string' || !rebuildStatuses.includes(status)
        || !Array.isArray(needsConfiguration) || !needsConfiguration.every(role => typeof role === 'string')) {
      throw new Error('元数据重建项目格式无效')
    }
    return { kind, key, status, needsConfiguration }
  })
  return { items, blocker: value.blocker }
}

function publicReply(action, value, session) {
  if (action === 'history') return {
    ...fields(value, 'nextCursor'),
    rows: value.rows.map(row => fields(row, 'cursor kind key jobId status hidden updatedMs subjectKind runId action revision stageCount retryOf subjectId')),
  }
  const status = fields(value, 'reportId directory startedAt closedAt interrupted clean mode pending rebuiltAt')
  if (status.rebuiltAt != null && (!Number.isSafeInteger(status.rebuiltAt) || Math.abs(status.rebuiltAt) > 8.64e15)) {
    throw new Error('元数据重建回执时间无效')
  }
  const items = value.items.map(item => fields(item, 'id kind key state fields generation actions reason source needsConfiguration',
    ['fields', 'actions', 'needsConfiguration']))
  // 原生启动阶段发现的故障可能先于持久报告，仍在受限页保留其原因。
  if (status.mode === 'normal' && session.mode === 'recovery' && session.reason) {
    status.mode = 'recovery'
    items.push({ id: 'startup', kind: 'metadata', key: 'startup', state: 'unavailable', fields: [], generation: 0, actions: [], reason: session.reason })
  }
  status.items = items
  if (value.rebuild != null) status.rebuild = rebuildPreview(value.rebuild)
  return status
}

export function bindMetadata(contents, page, { root, session, restart, checkBrowser }) {
  // 同一页面的复查、计划、重建、取消与重启串行，避免跨报告顺序提交。
  let queue = Promise.resolve()
  contents.ipc.handle('ssmt4:metadata', (event, ...args) => {
    if (!authorizedFrame(contents, page, event)) return null
    const allowed = command(args)
    if (!allowed) return null
    const [action] = allowed
    const trace = operation(contents, { module: 'metadata', event: action, code: 'ELECTRON_METADATA' }, action === 'status' || action === 'history')
    const input = action === 'plan' ? JSON.stringify(args[1])
      : action === 'rebuild' ? JSON.stringify({ reportId: args[1] }) : undefined
    const result = queue.then(async () => {
      const query = action === 'restart' ? ['status'] : allowed
      // 浏览器观测失败可继续走原生复查，但必须明确标记浏览器项不可用。
      if (session.mode === 'normal' && observesBrowser.includes(action)) {
        const fresh = await Promise.resolve().then(checkBrowser).catch(() => false)
        if (fresh !== true) query.push('--browser-unavailable')
      }
      const { stdout } = await executeNative(helperPath(root), ['ui-metadata', ...query], {
        cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, input,
      }, trace.id)
      const value = publicReply(action, JSON.parse(stdout), session)
      // 重启不接收路径或计划内容，只在宿主当前确认存在待办时提交。
      if (action === 'restart' && value.pending === true) await restart()
      return trace.success({ value })
    }).catch(async error => {
      const failure = await trace.failure(error, {
        native: error.native,
        message: error.errorCode === 'METADATA_REPORT_STALE' ? '报告已过期，请重新校验并选择。' : '数据恢复操作失败。',
        errorCode: error.errorCode ?? 'METADATA_OPERATION_FAILED',
      })
      if (!failure.operationId && error.operationId) failure.operationId = error.operationId
      return failure
    })
    queue = result
    return result
  })
}
