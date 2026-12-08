import { browserOfflineCheck, fields, identifier, installedGameKey, isProfileOrigin, plain } from './metadata-protocol.mjs'

const rebuildStatuses = ['trusted', 'original', 'unavailable', 'archive']
const browserKinds = ['browser', 'browser-bookmarks', 'browser-mod-preferences', 'browser-draft']
// 原生发布协议按角色区分数据库和浏览器，不能用普通项目充当重建明细。
const databaseReceiptKinds = [
  'database-schema', 'database-other', 'game_directory_imports', 'game_launch_profiles',
  'installed-component', 'installed-game', 'migoto_global', 'migoto_importer_options', 'proton_imports',
]
const rebuildOutcomes = ['verified', 'verifiedPublicOnly', 'notSelected', 'unavailable', 'needsConfiguration', 'notVerified']
const itemSources = ['trusted', 'backup', 'previous', 'fullBackup']
const previousKinds = ['config-home-games', 'config-game', 'game_launch_profiles']
const receiptStates = ['awaitingCheck', 'conflict', 'unavailable']
// 阻断原因只转发页面认识的文案键，不显示宿主的路径或系统错误。
const planBlockers = new Set([
  'dataRecovery.reason.configReadOnly', 'dataRecovery.reason.gameConfigReadOnly', 'dataRecovery.reason.targetReadOnly',
  'dataRecovery.reason.targetSpaceInsufficient',
  'dataRecovery.reason.browserProfileCompensation',
])

const text = value => typeof value === 'string'
const optionalText = value => value === undefined || text(value)
const emptyList = value => Array.isArray(value) && value.length === 0
const count = value => Number.isSafeInteger(value) && value >= 0

function validRebuildLinks({ id, status, kind, requires }) {
  // 归档和不可用项仍能展示，但不能交付可选 ID。只有可选项才能引用依赖。
  if (requires !== undefined && (!id || !identifier(requires))) return false
  if (id === undefined) return true
  const selectable = status !== 'unavailable' && status !== 'archive' && kind !== 'database'
  return selectable && identifier(id)
}

function rebuildItem(item) {
  const row = fields(item, 'id kind key status needsConfiguration reason game requires runtimeRefs',
    ['needsConfiguration', 'runtimeRefs'])
  const { kind, key, status, needsConfiguration, reason, game, runtimeRefs } = row
  const validTextFields = text(kind) && text(key) && optionalText(reason) && optionalText(game)
  const validLists = Array.isArray(needsConfiguration) && (runtimeRefs === undefined || Array.isArray(runtimeRefs))
  if (!validTextFields || !validLists || !rebuildStatuses.includes(status) || !validRebuildLinks(row)) {
    throw new Error('元数据重建项目格式无效')
  }
  return row
}

// 阻断值必须显式给出；null 表示当前没有阻断。
const validPreview = value => plain(value) && Array.isArray(value.items) && (value.blocker === null || text(value.blocker))

function rebuildPreview(value) {
  if (!validPreview(value) || typeof value.schemaOnly !== 'boolean') throw new Error('元数据重建预览格式无效')
  return { items: value.items.map(rebuildItem), blocker: value.blocker, schemaOnly: value.schemaOnly }
}

function browserProfileItem(item) {
  const row = fields(item, 'id origin kind reason')
  const { origin, kind, reason } = row
  // 没有可选 ID 的条目必须附原因；不能用普通浏览器条目表示可选的重建记录。
  const allowedOrigin = origin === null || isProfileOrigin(origin)
  if (!allowedOrigin || !browserKinds.includes(kind) || !optionalText(reason) || !validBrowserChoice(row)) {
    throw new Error('浏览器档案重建项目格式无效')
  }
  return row
}

function validBrowserChoice({ id, origin, kind, reason }) {
  if (id === undefined) return Boolean(reason)
  return origin !== null && kind !== 'browser' && identifier(id)
}

function browserProfilePreview(value) {
  if (!validPreview(value)) throw new Error('浏览器档案重建预览格式无效')
  return { items: value.items.map(browserProfileItem), blocker: value.blocker }
}

// 发布回执以毫秒表示时间；超出 Date 的范围时不能展示为有效的发布时间。
function validReceipt(time) {
  return time == null || (Number.isSafeInteger(time) && Math.abs(time) <= 8.64e15)
}

function rebuildReceipt(value, time, kinds) {
  // 编号必须与宿主发布顺序一致，不能展示重复或乱序的步骤。
  if (time == null || !Array.isArray(value) || !value.length) throw new Error('元数据重建回执明细无效')
  return value.map((item, index) => {
    const row = fields(item, 'number kind outcome')
    if (row.number !== index + 1 || !kinds.includes(row.kind) || !rebuildOutcomes.includes(row.outcome)) {
      throw new Error('元数据重建回执项目无效')
    }
    return row
  })
}

const verifiedPhases = ['settled', 'settling']
const planPhases = ['queued', 'publishing', ...verifiedPhases]

// 逐项回读只属于条目计划；整库和档案的结果走各自的发布回执。
function validPlanScope(scope, phase, items) {
  if (!['items', 'database', 'browser'].includes(scope) || !Array.isArray(items)) return false
  if (scope === 'items') return items.length > 0
  return items.length === 0 && !verifiedPhases.includes(phase)
}

function validPlanOptions({ kind, key, source, privateFieldsUnverified }) {
  const privateValid = privateFieldsUnverified === undefined || (kind === 'config-game' && privateFieldsUnverified === true)
  const sourceValid = source === undefined || (source === 'portable' && kind === 'config-home-games' && key === 'global')
  return privateValid && sourceValid
}

function verifiedInPhase(verified, phase) {
  // 队列尚未回读；进入结算后，每个条目都必须已验证。
  return phase === 'queued' ? !verified : !verifiedPhases.includes(phase) || verified
}

function planItem(item, phase) {
  // 只交付稳定业务键和回读结果，不交付索引配置值、凭据或文件见证。
  const row = fields(item, 'kind key verified privateFieldsUnverified source')
  const { kind, key, verified } = row
  if (!text(kind) || !text(key) || typeof verified !== 'boolean' || !validPlanOptions(row) || !verifiedInPhase(verified, phase)) {
    throw new Error('恢复项目回读记录无效')
  }
  return row
}

function planProgress(value, pending) {
  const result = fields(value, 'scope phase settledAt')
  const { scope, phase, settledAt } = result
  // 发布时间只在整批结算之后存在，不能用单个项目的回读代替。
  const settled = phase === 'settled'
  const validTime = settled ? settledAt != null && validReceipt(settledAt) : settledAt == null
  if (!planPhases.includes(phase) || pending !== !settled
      || !validTime || !validPlanScope(scope, phase, value.items)) throw new Error('恢复计划回执无效')
  // 只公开待办阻断；已封存的计划不再把临时阻断交给页面。
  if (pending && planBlockers.has(value.blocker)) result.blocker = value.blocker
  result.items = value.items.map(item => planItem(item, phase))
  return result
}

function restoreOnly(actions) {
  return Array.isArray(actions) && actions.length === 1 && actions[0] === 'restore'
}

function validPrevious({ kind, id, generation, fields, actions }) {
  // 上一代只作为独立还原选项，仍绑定当前头代次，不能参与同组保存回执。
  return previousKinds.includes(kind) && identifier(id) && Number.isSafeInteger(generation)
    && generation >= 2 && Array.isArray(fields) && restoreOnly(actions)
}

function validFullBackup(row) {
  // 全局配置整文件恢复只在配置已损坏时提供，不表示有可安全挑选的字段。
  const { kind, key, state, id, fields, actions, needsConfiguration } = row
  const eligible = kind === 'config-home-games' && key === 'global' && state === 'corrupted'
  const wholeFile = emptyList(fields) && (needsConfiguration === undefined || emptyList(needsConfiguration))
  return eligible && identifier(id) && wholeFile && restoreOnly(actions)
}

function validateRecoverySource(row) {
  if (row.source !== undefined && !itemSources.includes(row.source)) throw new Error('元数据恢复来源无效')
  if (row.source === 'previous' && !validPrevious(row)) throw new Error('元数据上一代恢复项目格式无效')
  if (row.source === 'fullBackup' && !validFullBackup(row)) throw new Error('元数据全局配置整文件恢复项目格式无效')
}

function validGameEvidence({ kind, source, key, id }) {
  return kind === 'installed-game' && source === 'trusted' && installedGameKey(key) && identifier(id)
}

function recoveryItem(item) {
  const row = fields(item, 'id kind key state fields generation actions reason source needsConfiguration',
    ['fields', 'actions', 'needsConfiguration'])
  // 旧报告保存的是原始文案；迁移到稳定原因键，不要求用户先重做检查。
  if (browserKinds.includes(row.kind) && row.reason === 'Chromium 档案须离线核对') {
    row.reason = 'dataRecovery.reason.browserOfflineRequired'
  }
  validateRecoverySource(row)
  // 补回安装副本只接受已确认的安装代次和可信报告项目。
  if (item.repairableGameEvidence !== undefined) {
    if (item.repairableGameEvidence !== true || !validGameEvidence(row)) throw new Error('安装恢复副本修复目标无效')
    row.repairableGameEvidence = true
  }
  return withReceiptGroup(row, item)
}

function withReceiptGroup(row, { receiptGroup, receiptState }) {
  // 组回执只允许可信来源带回，不能从备份选项构造新的组关联。
  if (receiptGroup == null && receiptState == null) return row
  if (row.source !== 'trusted' || !identifier(receiptGroup) || !receiptStates.includes(receiptState)) {
    throw new Error('元数据保存回执格式无效')
  }
  return { ...row, receiptGroup, receiptState }
}

function safeRepairReply(value, session) {
  const { outcome, reportRebuilt, headResults, unverifiedHeadResults } = value
  // 已保护或仍待办的结果不携带报告；其余报告走同样的公开投影。
  if (['pending', 'protected'].includes(outcome)) return { outcome }
  if (outcome === 'unavailable') return { outcome, report: publicStatus(value.report, session) }
  if (!['repaired', 'noChange'].includes(outcome) || typeof reportRebuilt !== 'boolean'
      || !count(headResults) || !count(unverifiedHeadResults)
      || (outcome === 'repaired') !== (reportRebuilt || headResults > 0)) {
    throw new Error('安全修复回执格式无效')
  }
  return { outcome, reportRebuilt, headResults, unverifiedHeadResults, report: publicStatus(value.report, session) }
}

export function browserCheckReply(value, session) {
  const { outcome } = value
  if (['checked', 'partial'].includes(outcome)) return { outcome, report: publicStatus(value.report, session) }
  // 忙碌或不可用的读档没有生成新报告，不能用此前结果充当本轮回执。
  if (['busy', 'unavailable'].includes(outcome) && !Object.hasOwn(value, 'report')) return { outcome }
  throw new Error('浏览器检查回执格式无效')
}

export function publicReply(action, value, session) {
  if (action === browserOfflineCheck) return browserCheckReply(value, session)
  if (action === 'safe-repair') return safeRepairReply(value, session)
  // 历史只供查看，不交付原任务参数；游标是文本，不重排或转为数字。
  if (action === 'history') return {
    ...fields(value, 'nextCursor'),
    rows: value.rows.map(row => fields(row, 'cursor kind key jobId status hidden updatedMs subjectKind runId action revision stageCount retryOf subjectId')),
  }
  return publicStatus(value, session)
}

// 顺序与页面使用的公开回执一致；类型与发布时间必须来自同一重建动作。
const statusProjections = Object.entries({
  planProgress: (value, status) => planProgress(value, status.pending),
  rebuild: rebuildPreview,
  browserProfileRebuild: browserProfilePreview,
  databaseRebuildReceipt: (value, status) => rebuildReceipt(value, status.rebuiltAt, databaseReceiptKinds),
  browserProfileRebuildReceipt: (value, status) => rebuildReceipt(value, status.browserProfileRebuiltAt, browserKinds),
})

function startupIssue(id, reason) {
  return { id, kind: 'metadata', key: 'startup', state: 'unavailable', fields: [], generation: 0, actions: [], reason }
}

function addStartupIssues(status, session) {
  // 原生报告随复查更新；只有报告外的桌面引导失败才保留到本轮退出。
  if (status.mode === 'normal' && session.reason) {
    status.mode = 'recovery'
    status.items.push(startupIssue('startup', session.reason))
  }
  if (['dataRecovery.reason.profileViewUnavailable', 'dataRecovery.reason.profileInUse'].includes(session.profileIssue)) {
    status.mode = 'recovery'
    status.items.push(startupIssue('profile-view', session.profileIssue))
  }
}

function publicStatus(value, session) {
  const status = fields(value, 'reportId directory startedAt closedAt interrupted clean mode pending rebuiltAt browserProfileRebuiltAt')
  // 时间字段单独校验，即使本次报告没有附带重建明细。
  if (!validReceipt(status.rebuiltAt) || !validReceipt(status.browserProfileRebuiltAt)) {
    throw new Error('元数据重建回执时间无效')
  }
  status.items = value.items.map(recoveryItem)
  addStartupIssues(status, session)
  for (const [key, project] of statusProjections) {
    if (value[key] != null) status[key] = project(value[key], status)
  }
  return status
}

function evidenceErrorParams({ errorCode, errorParams }) {
  // 部分修复只公开已完成的数量；不传播任何其它原生失败参数。
  const completed = errorParams?.completed
  if (errorCode === 'METADATA_GAME_EVIDENCE_PARTIAL' && text(completed) && /^[0-2]$/.test(completed)) return { completed }
}

export function metadataFailure(action, reply, error) {
  // 日志写者可能失联，仍须保留原生助手交付的编号。
  if (!reply.operationId && error?.operationId) reply.operationId = error.operationId
  if (action === 'repair-game-evidence') {
    const params = evidenceErrorParams(reply)
    if (params) reply.errorParams = params
    else delete reply.errorParams
  }
  // 逐项计划和档案重建不需要原生错误参数，不能把内部回执发送给页面。
  if (action === 'plan' || action === 'rebuild-browser-profile') delete reply.errorParams
  return reply
}
