// 缓存和下载共用一条原生套接字，渲染器只持有有界操作号及不含路径的参数。
const emptyOperations = new Set(['cacheScan', 'cachePolicy', 'cacheAutoStatus'])
// 安全清理只绑定宿主完成的盘点号；读取进度则使用独立的执行号。
const identifierFields = new Map([
  ['cacheStatus', 'operationId'], ['cacheSummary', 'scanId'],
  ['cacheCleanSafe', 'scanId'], ['cacheCleanStatus', 'operationId'],
])
const policyFields = ['enabled', 'limitGiB', 'retentionDays', 'onStartup']

const object = value => value && Object.getPrototypeOf(value) === Object.prototype
const operationId = value => typeof value === 'string' && /^[0-9a-f]{1,8}-[0-9a-f]{1,32}-[0-9a-f]{1,16}$/.test(value)
const offset = value => Number.isSafeInteger(value) && value >= 0
const uint32 = value => offset(value) && value <= 0xffffffff
// 原生汇总使用无符号 64 位块数，回执保持十进制文本，避免跨进程转成浮点。
const decimal = value => typeof value === 'string' && /^(0|[1-9][0-9]{0,19})$/.test(value)
const itemId = value => decimal(value) && BigInt(value) <= 0xffffffffffffffffn
const previewMode = value => value === 'selected' || value === 'allUnused'
const sources = new Set(['download', 'game_install', 'proton', 'resource_updater', 'logs'])
const scopedOperations = new Set(['cacheSummary', 'cachePage', 'cacheCleanSafe', 'cachePreview'])

function previewIds(ids) {
  // 每批至多 96 个有界十进制编号，含诊断信封的完整请求也在套接字 4 KiB 上限内。
  return Array.isArray(ids) && ids.length > 0 && ids.length <= 96 && Array.from(ids).every(itemId)
}

function memberCursor(value) {
  // 代表编号的成员资格只能由持有快照的宿主复核。
  return object(value) && Reflect.ownKeys(value).length === 2 && Object.hasOwn(value, 'id')
    && Object.hasOwn(value, 'offset') && itemId(value.id) && offset(value.offset)
}

const detailFields = new Map([
  ['cachePage', { key: 'scanId', field: 'offset', accepts: offset }],
  ['cacheMembers', { key: 'scanId', field: 'cursor', accepts: memberCursor }],
  ['cacheCleanPage', { key: 'operationId', field: 'offset', accepts: offset }],
  ['cachePreview', { key: 'scanId', field: 'mode', accepts: previewMode }],
  ['cachePreviewAdd', { key: 'previewId', field: 'ids', accepts: previewIds }],
  ['cacheCleanConfirm', { key: 'previewId', field: 'confirmed', accepts: value => typeof value === 'boolean' }],
])

function policy(value) {
  if (!object(value) || Reflect.ownKeys(value).length !== policyFields.length) return false
  // 保存要求四项全部明确给出，不能把缺失的开关默认为启用或禁用。
  if (!policyFields.every(key => Object.hasOwn(value, key))) return false
  const { enabled, limitGiB, retentionDays, onStartup } = value
  return typeof enabled === 'boolean' && typeof onStartup === 'boolean' && uint32(limitGiB) && uint32(retentionDays)
}

// 这四类请求的最后一个参数可以限定分类；省略时由宿主使用不含日志的范围。
function requestWithId(args) {
  const [op, id, detail] = args
  const schema = detailFields.get(op)
  const length = schema ? 3 : 2
  const source = args[length]
  const scoped = args.length === length + 1 && scopedOperations.has(op) && sources.has(source)
  if (args.length !== length && !scoped) return null
  if (!operationId(id)) return null
  const key = schema?.key ?? identifierFields.get(op)
  if (!key || (schema && !schema.accepts(detail))) return null
  const request = { op, [key]: id }
  if (schema) request[schema.field] = detail
  if (scoped) request.source = source
  return request
}

export function cacheRequest(args) {
  const [op, value] = args
  if (emptyOperations.has(op)) return args.length === 1 ? { op } : null
  if (op === 'cacheSavePolicy') return args.length === 2 && policy(value) ? { op, policy: value } : null
  return requestWithId(args)
}

const states = new Set(['Safe', 'Retained', 'InUse', 'RecoveryRequired', 'Unknown'])
const phases = new Set(['scanning', 'complete', 'partial', 'failed'])
const cleanupPhases = new Set(['cleaning', 'complete', 'failed'])
const outcomes = new Set(['deleted', 'skipped', 'failed'])
const automaticPhases = new Set(['idle', 'scanning', 'cleaning', 'complete', 'failed'])
const amounts = ['allocated', 'estimated', 'safe', 'retained', 'inUse', 'recoveryRequired', 'unknown', 'shared']
const rowText = ['label', 'name', 'groupId', 'reason']

function capacity(value) {
  if (!object(value)) return false
  const { limit, over, protected: held, reasons } = value
  // 原因只说明不足的类别。局部盘点时可额外报告尚未计量的范围。
  return [limit, over, held].every(decimal) && Array.isArray(reasons)
    && reasons.every(reason => reason === 'Partial' || states.has(reason))
}

function summary(value) {
  // 明细和小计挂在同一份快照上，来源必须各出现一次，未知项单独计算。
  const { files, items, displayRows, safeItems, retainedItems } = value
  if (![files, items, displayRows, safeItems, retainedItems].every(offset) || !amounts.every(key => decimal(value[key]))) return false
  if (displayRows > items || (displayRows === 0 && items !== 0)) return false
  if (!capacity(value.capacity) || !Array.isArray(value.sources) || value.sources.length !== sources.size) return false
  const names = new Set(value.sources.map(source => source?.source))
  return names.size === sources.size && value.sources.every(source =>
    sources.has(source?.source) && offset(source.files) && decimal(source.allocated))
}

const reasonKey = code => typeof code === 'string' && /^cache\.reason\.[a-zA-Z][a-zA-Z0-9]*$/.test(code)

function reasonDetails({ reasonCode, reasonParams }) {
  // 旧回执可以只提供原文；只有携带原因键时才接受本地化参数。
  if (reasonCode === undefined) return reasonParams === undefined
  return reasonKey(reasonCode)
    && (reasonParams === undefined || (object(reasonParams)
      && Object.values(reasonParams).every(value => typeof value === 'string')))
}

function row(value) {
  if (!value || !itemId(value.id) || !rowText.every(key => typeof value[key] === 'string') || !reasonDetails(value)) return false
  const { source, taskId, state, selectable, shared, directory, orphaned, gameDownloadBlock, groupFiles, count } = value
  if (source !== null && !sources.has(source)) return false
  if (taskId !== null && !decimal(taskId)) return false
  const statesValid = states.has(state)
    && [selectable, shared, directory, orphaned, gameDownloadBlock].every(flag => typeof flag === 'boolean')
  return statesValid && offset(groupFiles) && offset(count) && count > 0
    && [value.allocated, value.estimated, value.groupAllocated].every(decimal)
}

function boundedPage({ items, next }, start, accepts) {
  // 续页从已返回页的末尾开始；短页不能带续页游标。
  if (!Array.isArray(items) || items.length > 50 || !items.every(accepts)) return false
  return next === null || (items.length === 50 && offset(next) && next === start + items.length)
}

function page(value, request) {
  const { source } = request
  return boundedPage(value, request.offset, item =>
    row(item) && (source === undefined ? item.source !== 'logs' : item.source === source))
}

function member(value) {
  // 成员只传原始编号和块数，不向界面暴露路径或宿主的内部元数据。
  return object(value) && Object.keys(value).length === 2 && itemId(value.id) && decimal(value.allocated)
}

function members(value, request) {
  return Object.keys(value).length === 2 && boundedPage(value, request.cursor.offset, member)
}

function started(value) {
  return operationId(value.operationId)
}

function progress({ processed, issueCount, issues }) {
  return offset(processed) && offset(issueCount) && Array.isArray(issues) && issues.every(issue => typeof issue === 'string')
}

function status(value) {
  // 本地化键和原文按下标对齐；空键保留原文，不能让后续问题错位。
  const { issueCodes, issues } = value
  return started(value) && phases.has(value.phase) && progress(value)
    && (issueCodes === undefined || (Array.isArray(issueCodes) && issueCodes.length === issues.length
      && issueCodes.every(code => code === null || reasonKey(code))))
}

function cleanupStatus(value) {
  const { phase, total, processed, deleted, skipped, failed, rescanId, issues, issueDetails } = value
  // 进度只展示已报告的处理数，并且重扫必须持自己的宿主编号。
  return started(value) && cleanupPhases.has(phase) && progress(value)
    && [total, deleted, skipped, failed].every(offset) && processed <= total
    && (rescanId === null || operationId(rescanId))
    && (issueDetails === undefined || (Array.isArray(issueDetails) && issueDetails.length === issues.length
      && issueDetails.every(detail => detail === null || cleanupIssue(detail))))
}

function cleanupIssue(value) {
  if (!object(value)) return false
  const { id, code, reason } = value
  return itemId(id) && typeof code === 'string' && code.length > 0 && code.length <= 64
    && typeof reason === 'string' && reasonDetails(value)
}

function cleanupRow(value) {
  if (!cleanupIssue(value)) return false
  const { source, taskId, outcome } = value
  return sources.has(source) && (taskId === null || decimal(taskId)) && outcomes.has(outcome)
}

function cleanupPage(value, request) {
  return boundedPage(value, request.offset, cleanupRow)
}

function automaticStatus({ enabled, phase, operationId: operation, scanId, cleanId, triggers, issue }) {
  // 空闲或只盘点的后台回执可以没有执行号，启动也是实际的触发来源。
  const ids = [operation, scanId, cleanId].every(id => id === null || operationId(id))
  return typeof enabled === 'boolean' && automaticPhases.has(phase) && ids
    && (phase !== 'complete' || scanId !== null)
    && (cleanId === null || cleanId === operation)
    && Array.isArray(triggers) && triggers.every(trigger => trigger === 'startup' || (trigger !== 'logs' && sources.has(trigger)))
    && (issue === null || typeof issue === 'string')
}

function preview(value) {
  const { previewId, projects, items, files, estimated, retained, retainedItems } = value
  // 预览是可确认的一次性范围，任何一项汇总缺失都不能当作空结果。
  return operationId(previewId) && [projects, items, files, retainedItems].every(offset)
    && [projects, files, retainedItems].every(count => count <= items) && decimal(estimated) && decimal(retained)
}

function activePolicy({ active, activeIssue }) {
  // 启动时策略损坏也有可读快照，系统仍允许保存当天的修复。
  return active === null ? typeof activeIssue === 'string' : policy(active) && activeIssue === null
}

function savedPolicy(value) {
  return policy(value.saved) && activePolicy(value)
}

function policySnapshot(value) {
  // 只有读取能返回待修复草稿；它不能冒充已经保存的策略。
  if (value.saved === null) return typeof value.savedIssue === 'string' && policy(value.defaults) && activePolicy(value)
  return savedPolicy(value)
}

const responses = new Map([
  ['cacheScan', started], ['cacheStatus', status],
  ['cacheSummary', summary], ['cachePage', page],
  ['cacheMembers', members],
  ['cachePolicy', policySnapshot], ['cacheSavePolicy', savedPolicy],
  ['cacheCleanSafe', started], ['cacheCleanStatus', cleanupStatus],
  ['cacheCleanPage', cleanupPage],
  ['cachePreview', preview], ['cachePreviewAdd', preview], ['cacheCleanConfirm', started],
  ['cacheAutoStatus', automaticStatus],
])

export function validCacheReply(request, value) {
  // 状态回执必须对应原请求里的操作号，旧扫描或旧清理结果都不能替换当前轮。
  if (request.operationId !== undefined && value?.operationId !== request.operationId) return false
  return object(value) && responses.get(request.op)?.(value, request) === true
}
