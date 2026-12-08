import { writeFileSync } from 'node:fs'
import { isAbsolute } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { executeNative, parseNativeReply } from '../shared/helper-error.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { bindCheckControl, checkReport } from './recovery-check.mjs'

// IPC 选择只识别发布过的角色 ID；不能自行指定归档文件、SQL 或本地路径。
const identifier = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
// 只有普通对象可以进入投影；数组、空值和原型扩展都不是协议记录。
const plain = value => value != null && Object.getPrototypeOf(value) === Object.prototype
const exact = (value, keys) => plain(value) && Object.keys(value).length === keys.length
  && keys.every(key => Object.hasOwn(value, key))
// 这些枚举按原生恢复协议分类，不能把普通项目作为数据库或浏览器重建明细。
const rebuildStatuses = ['trusted', 'original', 'unavailable', 'archive']
const browserKinds = ['browser', 'browser-bookmarks', 'browser-mod-preferences', 'browser-draft']
const databaseReceiptKinds = [
  'database-schema', 'database-other', 'game_directory_imports', 'game_launch_profiles',
  'installed-component', 'installed-game', 'migoto_global', 'migoto_importer_options', 'proton_imports',
]
const rebuildOutcomes = ['verified', 'verifiedPublicOnly', 'notSelected', 'unavailable', 'needsConfiguration', 'notVerified']
const rebuildActions = ['rebuild', 'rebuild-browser-profile']
const observesBrowser = ['check', 'plan', 'rebuild']
const selectionActions = ['restore', 'accept', 'keep']
const itemSources = ['trusted', 'backup', 'previous', 'fullBackup']
const previousKinds = ['config-home-games', 'config-game', 'game_launch_profiles']
const receiptStates = ['awaitingCheck', 'conflict', 'unavailable']
// 阻断原因只转发页面认识的文案键，不显示宿主的路径或系统错误。
const planBlockers = new Set([
  'dataRecovery.reason.configReadOnly', 'dataRecovery.reason.gameConfigReadOnly', 'dataRecovery.reason.targetReadOnly',
  'dataRecovery.reason.targetSpaceInsufficient',
  'dataRecovery.reason.browserProfileCompensation',
])

// 这份回执先于 Chromium 就绪，档案无效时必须拒绝启动，不能回落到默认档案。
// UUID 和绝对档案路径绑定本次宿主会话；恢复模式严禁观测原浏览器档案。
function handshake(raw) {
  const value = JSON.parse(raw)
  if (!uuid.test(value?.sessionId ?? '') || !['normal', 'recovery'].includes(value.mode)
      || typeof value.profile !== 'string' || !isAbsolute(value.profile)
      || typeof value.needsAttention !== 'boolean' || typeof value.resourceMissing !== 'boolean'
      || typeof value.databaseReady !== 'boolean' || typeof value.observeBrowser !== 'boolean'
      || typeof value.reportAttention !== 'boolean'
      || (value.mode === 'recovery' && value.observeBrowser)
      || (value.reason != null && typeof value.reason !== 'string')) throw new Error('元数据会话回执无效')
  return value
}

export function openMetadataSession() {
  // Rust 持有租约，并在真实窗口退出后核对本轮封存回执。
  const state = handshake(process.env.SSMT4_METADATA_HANDSHAKE)
  const marker = process.env.SSMT4_METADATA_CLOSED_FILE
  if (!marker || !isAbsolute(marker)) throw new Error('托管会话缺少关闭回执路径')
  return { ...state, close: async clean => { if (clean) writeFileSync(marker, state.sessionId, { flag: 'wx', mode: 0o600 }) } }
}

function validSelection(value) {
  if (!exact(value, ['reportId', 'items']) || !identifier(value.reportId)
      || !Array.isArray(value.items) || !value.items.length || value.items.length > 8192) return false
  // 列表顺序作为用户选择送交宿主；重复角色不是两次变更，直接拒绝。
  const seen = new Set()
  for (const item of value.items) {
    if (!exact(item, ['id', 'action']) || !identifier(item.id) || !selectionActions.includes(item.action)
        || seen.has(item.id)) return false
    seen.add(item.id)
  }
  return true
}

function validRebuildSelection(value, allowEmpty) {
  // 只允许有限个固定长度 ID，序列化后仍在原生请求的字节上限内。
  if (!exact(value, ['reportId', 'items']) || !identifier(value.reportId)
      || !Array.isArray(value.items) || (!allowEmpty && !value.items.length) || value.items.length > 8192) return false
  const seen = new Set()
  for (const id of value.items) {
    if (!identifier(id) || seen.has(id)) return false
    seen.add(id)
  }
  return true
}

function command(args) {
  const [action, value] = args
  // 先检查精确参数个数；正文另外进 stdin，不让调用者改写命令行。
  if (args.length === 1 && ['status', 'check', 'safe-repair', 'cancel', 'restart', 'history'].includes(action)) return [action]
  if (args.length !== 2) return null
  if (action === 'check' && typeof value === 'string' && value.length === 36 && uuid.test(value)) return [action]
  // 游标保持十进制字符串，避免 JS 对 i64 边界附近的任务号舍入。
  if (action === 'history' && typeof value === 'string' && /^[1-9][0-9]{0,18}$/.test(value)
      && (value.length < 19 || value <= '9223372036854775807')) return [action, value]
  if (rebuildActions.includes(action) && validRebuildSelection(value, action === 'rebuild')) return [action]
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
  if (!plain(value) || !Array.isArray(value.items) || typeof value.schemaOnly !== 'boolean'
      || (value.blocker !== null && typeof value.blocker !== 'string')) {
    throw new Error('元数据重建预览格式无效')
  }
  // 归档与不可用项仍在预览中展示，但不能交付可选 ID。
  const items = value.items.map(item => {
    const row = fields(item, 'id kind key status needsConfiguration reason game requires runtimeRefs',
      ['needsConfiguration', 'runtimeRefs'])
    const { id, kind, key, status, needsConfiguration, reason, game, requires, runtimeRefs } = row
    const unavailable = status === 'unavailable' || status === 'archive' || kind === 'database'
    if (typeof kind !== 'string' || typeof key !== 'string' || !rebuildStatuses.includes(status)
        || !Array.isArray(needsConfiguration) || (runtimeRefs !== undefined && !Array.isArray(runtimeRefs))
        || (id !== undefined && (!identifier(id) || unavailable))
        || (reason !== undefined && typeof reason !== 'string') || (game !== undefined && typeof game !== 'string')
        || (requires !== undefined && (!id || !identifier(requires)))) {
      throw new Error('元数据重建项目格式无效')
    }
    return row
  })
  return { items, blocker: value.blocker, schemaOnly: value.schemaOnly }
}

function isProfileOrigin(origin) {
  if (origin === 'file://') return true
  // 与原生来源标识一致：只准规范回环来源，不准站点、路径、查询或凭据。
  const url = typeof origin === 'string' ? URL.parse(origin) : null
  return url?.protocol === 'http:' && url.hostname === '127.0.0.1' && url.origin === origin
}

function browserProfilePreview(value) {
  if (!plain(value) || !Array.isArray(value.items) || (value.blocker !== null && typeof value.blocker !== 'string')) {
    throw new Error('浏览器档案重建预览格式无效')
  }
  // 条目没有可选 ID 时必须给出原因，显示用的来源也仍受规范化约束。
  const items = value.items.map(item => {
    const row = fields(item, 'id origin kind reason')
    const { id, origin, kind, reason } = row
    const supported = kind !== 'browser' && browserKinds.includes(kind)
    const canonical = isProfileOrigin(origin)
    if ((origin !== null && !canonical) || (!supported && kind !== 'browser')
        || (reason !== undefined && typeof reason !== 'string')
        || (id === undefined ? !reason : !identifier(id) || !canonical || !supported)) {
      throw new Error('浏览器档案重建项目格式无效')
    }
    return row
  })
  return { items, blocker: value.blocker }
}

// 数据库和浏览器档案的宿主发布回执都使用毫秒，且须能转换为日期。
function validReceipt(time) {
  return time == null || (Number.isSafeInteger(time) && Math.abs(time) <= 8.64e15)
}

function rebuildReceipt(value, time, kinds) {
  // 编号必须与宿主发布顺序一致，避免把同一回执的步骤显示成重复或乱序。
  if (time == null || !Array.isArray(value) || !value.length) throw new Error('元数据重建回执明细无效')
  return value.map((item, index) => {
    const row = fields(item, 'number kind outcome')
    if (row.number !== index + 1 || !kinds.includes(row.kind) || !rebuildOutcomes.includes(row.outcome)) {
      throw new Error('元数据重建回执项目无效')
    }
    return row
  })
}

// 与预览一样，只转发稳定业务键和回读结果，不能把索引里的配置值或文件见证透传给页面。
function planProgress(value, pending) {
  const result = fields(value, 'scope phase settledAt')
  const { scope, phase, settledAt } = result
  const settled = phase === 'settled'
  if (!['items', 'database', 'browser'].includes(scope) || !['queued', 'publishing', 'settling', 'settled'].includes(phase)
      || pending !== !settled || (settled ? settledAt == null || !validReceipt(settledAt) : settledAt != null)
      || !Array.isArray(value.items) || (scope === 'items') !== (value.items.length > 0)
      || (scope !== 'items' && (settled || phase === 'settling'))) throw new Error('恢复计划回执无效')
  // 只公开待办阻断；已封存的计划不再把临时阻断交给页面。
  if (pending && planBlockers.has(value.blocker)) result.blocker = value.blocker
  result.items = value.items.map(item => {
    const row = fields(item, 'kind key verified privateFieldsUnverified source')
    if (typeof row.kind !== 'string' || typeof row.key !== 'string' || typeof row.verified !== 'boolean'
        || (row.privateFieldsUnverified !== undefined && (row.kind !== 'config-game' || row.privateFieldsUnverified !== true))
        || (row.source !== undefined && (row.source !== 'portable' || row.kind !== 'config-home-games' || row.key !== 'global'))
        || (phase === 'queued' && row.verified) || ((settled || phase === 'settling') && !row.verified)) {
      throw new Error('恢复项目回读记录无效')
    }
    return row
  })
  return result
}

function recoveryItem(item) {
  const row = fields(item, 'id kind key state fields generation actions reason source needsConfiguration',
    ['fields', 'actions', 'needsConfiguration'])
  // 组回执只允许可信来源带回，不能从备份选项构造新的组关联。
  const { receiptGroup, receiptState } = item
  if (row.source !== undefined && !itemSources.includes(row.source)) {
    throw new Error('元数据恢复来源无效')
  }
  // 上一代只作为独立还原选项，仍绑定当前头代次，不能参与同组保存回执。
  if (row.source === 'previous' && (!previousKinds.includes(row.kind) || !identifier(row.id)
      || !Number.isSafeInteger(row.generation) || row.generation < 2 || !Array.isArray(row.fields)
      || !Array.isArray(row.actions) || row.actions.length !== 1 || row.actions[0] !== 'restore')) {
    throw new Error('元数据上一代恢复项目格式无效')
  }
  if (row.source === 'fullBackup' && (row.kind !== 'config-home-games' || row.key !== 'global'
      || row.state !== 'corrupted' || !identifier(row.id) || !Array.isArray(row.fields) || row.fields.length !== 0
      || !Array.isArray(row.actions) || row.actions.length !== 1 || row.actions[0] !== 'restore'
      || (row.needsConfiguration !== undefined && (!Array.isArray(row.needsConfiguration) || row.needsConfiguration.length !== 0)))) {
    throw new Error('元数据全局配置整文件恢复项目格式无效')
  }
  if (receiptGroup == null && receiptState == null) return row
  if (row.source !== 'trusted' || !identifier(receiptGroup) || !receiptStates.includes(receiptState)) {
    throw new Error('元数据保存回执格式无效')
  }
  return { ...row, receiptGroup, receiptState }
}

function safeRepairReply(value, session) {
  const { outcome } = value
  // 已保护或仍待办的结果不携带报告；其余报告都走与普通状态相同的脱敏投影。
  if (outcome === 'pending' || outcome === 'protected') return { outcome }
  if (outcome === 'unavailable') return { outcome, report: publicStatus(value.report, session) }
  const { reportRebuilt, headResults, unverifiedHeadResults } = value
  const count = n => Number.isSafeInteger(n) && n >= 0
  if (!['repaired', 'noChange'].includes(outcome) || typeof reportRebuilt !== 'boolean'
      || !count(headResults) || !count(unverifiedHeadResults)
      || (outcome === 'repaired') !== (reportRebuilt || headResults > 0)) {
    throw new Error('安全修复回执格式无效')
  }
  return { outcome, reportRebuilt, headResults, unverifiedHeadResults, report: publicStatus(value.report, session) }
}

function publicReply(action, value, session) {
  if (action === 'safe-repair') return safeRepairReply(value, session)
  if (action === 'history') return {
    ...fields(value, 'nextCursor'),
    rows: value.rows.map(row => fields(row, 'cursor kind key jobId status hidden updatedMs subjectKind runId action revision stageCount retryOf subjectId')),
  }
  return publicStatus(value, session)
}

// 可选投影按既有顺序处理；每类回执分别绑定对应的发布时间和明细类型。
const statusProjections = Object.entries({
  planProgress: (value, status) => planProgress(value, status.pending),
  rebuild: rebuildPreview,
  browserProfileRebuild: browserProfilePreview,
  databaseRebuildReceipt: (value, status) => rebuildReceipt(value, status.rebuiltAt, databaseReceiptKinds),
  browserProfileRebuildReceipt: (value, status) => rebuildReceipt(value, status.browserProfileRebuiltAt, browserKinds),
})

function publicStatus(value, session) {
  const status = fields(value, 'reportId directory startedAt closedAt interrupted clean mode pending rebuiltAt browserProfileRebuiltAt')
  if (!validReceipt(status.rebuiltAt) || !validReceipt(status.browserProfileRebuiltAt)) {
    throw new Error('元数据重建回执时间无效')
  }
  const items = value.items.map(recoveryItem)
  // 已写入恢复报告的启动异常随复查更新；仅原生报告外的桌面引导失败保留到本轮退出。
  if (status.mode === 'normal' && session.reason) {
    status.mode = 'recovery'
    items.push({ id: 'startup', kind: 'metadata', key: 'startup', state: 'unavailable', fields: [], generation: 0, actions: [], reason: session.reason })
  }
  if (session.profileIssue === 'dataRecovery.reason.profileViewUnavailable' || session.profileIssue === 'dataRecovery.reason.profileInUse') {
    status.mode = 'recovery'
    items.push({ id: 'profile-view', kind: 'metadata', key: 'startup', state: 'unavailable', fields: [], generation: 0, actions: [], reason: session.profileIssue })
  }
  status.items = items
  for (const [key, project] of statusProjections) {
    if (value[key] != null) status[key] = project(value[key], status)
  }
  return status
}

export function bindMetadata(contents, page, { root, session, restart, checkBrowser }) {
  const beginCheck = bindCheckControl(contents, page)
  // 同一页面的复查、计划、重建、取消与重启串行，避免跨报告顺序提交。
  bindOperation(contents, { page, channel: 'ssmt4:metadata', serial: true }, (_event, ...args) => {
    const allowed = command(args)
    if (!allowed) return null
    const [action] = allowed
    const profileRebuild = action === 'rebuild-browser-profile'
    const manual = action === 'check' && args.length === 2
    // 人工复查必须先取得独占取消槽，再进入写者队列。
    const job = manual && beginCheck(args[1])
    if (manual && !job) return null
    return {
      module: 'metadata', event: action, code: 'ELECTRON_METADATA', polling: action === 'status' || action === 'history',
      skip: result => result == null || result.errorCode === 'METADATA_CHECK_CANCELLED',
      failure: error => ({
        message: error.errorCode === 'METADATA_REPORT_STALE' ? '报告已过期，请重新校验并选择。' : '数据恢复操作失败。',
        errorCode: error.errorCode ?? 'METADATA_OPERATION_FAILED',
      }),
      // 日志写者可能失联，仍须保留原生助手交付的编号。
      onFailure: (reply, error) => {
        if (!reply.operationId && error?.operationId) reply.operationId = error.operationId
        // 逐项计划和档案重建无需原生错误参数，不能把回执内部信息送回页面。
        if (action === 'plan' || profileRebuild) delete reply.errorParams
        return reply
      },
      run: id => run(id).finally(() => job && job.finish()),
    }

    async function run(id) {
      const selection = action === 'plan' || rebuildActions.includes(action) ? args[1] : undefined
      const input = selection && JSON.stringify(selection)
      const query = action === 'restart' ? ['status'] : allowed
      // 浏览器观测失败可继续走原生复查，但必须明确标记浏览器项不可用。
      if (session.mode === 'normal' && observesBrowser.includes(action)) {
        const fresh = !job?.stopped && await Promise.resolve().then(() => checkBrowser(manual)).catch(() => false)
        if (fresh !== true) query.push('--browser-unavailable')
      }
      return finishReport(query, input, id)
    }

    async function finishReport(query, input, id) {
      const options = { cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, input }
      let report
      if (job) {
        const reply = await checkReport(helperPath(root), { query, options, id }, job)
        if ('error' in reply) return reply
        report = reply.value
      } else {
        const { stdout } = await executeNative(helperPath(root), ['ui-metadata', ...query], options, id)
        report = parseNativeReply(stdout)
      }
      const value = publicReply(action, report, session)
      // 重启不接收路径或计划内容，只在宿主当前确认存在待办时提交。
      if (action === 'restart' && value.pending === true) await restart()
      return { value }
    }
  })
}
