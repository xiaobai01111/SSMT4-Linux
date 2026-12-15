import { validCachePolicy as policy, validCacheSource, validCleanupMode } from '../../../src/shared/downloads.ts'

// 缓存和下载共用一条原生套接字，渲染器只持有有界操作号及不含路径的参数。
const object = value => value && Object.getPrototypeOf(value) === Object.prototype
const operationId = value => typeof value === 'string' && /^[0-9a-f]{1,8}-[0-9a-f]{1,32}-[0-9a-f]{1,16}$/.test(value)
const offset = value => Number.isSafeInteger(value) && value >= 0
// 原生汇总使用无符号 64 位块数，回执保持十进制文本，避免跨进程转成浮点。
const decimal = value => typeof value === 'string' && /^(0|[1-9][0-9]{0,19})$/.test(value)
const itemId = value => decimal(value) && BigInt(value) <= 0xffffffffffffffffn

function previewIds(ids) {
  // 每批至多 96 个有界十进制编号，含诊断信封的完整请求也在套接字 4 KiB 上限内。
  return Array.isArray(ids) && ids.length > 0 && ids.length <= 96 && Array.from(ids).every(itemId)
}

function memberCursor(value) {
  // 代表编号的成员资格只能由持有快照的宿主复核。
  return object(value) && Reflect.ownKeys(value).length === 2 && Object.hasOwn(value, 'id')
    && Object.hasOwn(value, 'offset') && itemId(value.id) && offset(value.offset)
}

// 回执只检查基本类型与敏感路径边界；分页范围和阶段关系由盘点宿主核对。
const text = value => typeof value === 'string'
const keys = (object, fields, accepts) => fields.every(key => accepts(object?.[key]))
const array = (items, accepts) => Array.isArray(items) && items.every(accepts)
const nullable = check => value => value === null || check(value)
const amounts = ['allocated', 'estimated', 'safe', 'retained', 'inUse', 'recoveryRequired', 'unknown', 'shared']

// 块数可能超过 JS 的精确整数范围。不能把文本和数值相互转换。
function summary(value) {
  const { capacity } = value
  return keys(value, ['files', 'items', 'displayRows', 'safeItems', 'retainedItems'], offset) && keys(value, amounts, decimal)
    && keys(capacity, ['limit', 'over', 'protected'], decimal) && array(capacity.reasons, text)
    && array(value.sources, row => text(row?.source) && offset(row.files) && decimal(row.allocated))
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
  return itemId(value?.id) && keys(value, ['label', 'name', 'groupId', 'reason', 'state'], text)
    && keys(value, ['selectable', 'shared', 'directory', 'orphaned', 'gameDownloadBlock'], flag => typeof flag === 'boolean')
    && nullable(text)(value.source) && nullable(decimal)(value.taskId) && reasonDetails(value)
    && keys(value, ['groupFiles', 'count'], offset) && keys(value, ['allocated', 'estimated', 'groupAllocated'], decimal)
}

const page = accepts => ({ items, next }) => nullable(offset)(next) && array(items, accepts)

function member(value) {
  // 成员只传原始编号和块数，不向界面暴露路径或宿主的内部元数据。
  return object(value) && Object.keys(value).length === 2 && itemId(value.id) && decimal(value.allocated)
}

const memberPage = page(member)
const members = value => Object.keys(value).length === 2 && memberPage(value)
const started = value => operationId(value.operationId)

// 进度问题原文按数组透传，桥不会补齐或丢弃条目。
function progress(value) {
  return text(value.phase) && keys(value, ['processed', 'issueCount'], offset) && array(value.issues, text)
}

function status(value) {
  return progress(value) && (value.issueCodes === undefined || array(value.issueCodes, nullable(reasonKey)))
}

function cleanupStatus(value) {
  return progress(value) && keys(value, ['total', 'deleted', 'skipped', 'failed'], offset) && nullable(operationId)(value.rescanId)
    && (value.issueDetails === undefined || array(value.issueDetails, nullable(cleanupIssue)))
}

function cleanupIssue(value) {
  if (!object(value)) return false
  const { id, code, reason } = value
  return itemId(id) && typeof code === 'string' && code.length > 0 && code.length <= 64
    && typeof reason === 'string' && reasonDetails(value)
}

function cleanupRow(value) {
  return cleanupIssue(value) && validCacheSource(value.source) && nullable(decimal)(value.taskId) && text(value.outcome)
}

// 只检查字段在 JSON 中是否按约定表示，保留宿主返回的空标识。
function automaticStatus(value) {
  return typeof value.enabled === 'boolean' && text(value.phase) && array(value.triggers, text) && nullable(text)(value.issue)
    && keys(value, ['operationId', 'scanId', 'cleanId'], nullable(operationId))
}

function preview(value) {
  return operationId(value.previewId) && keys(value, ['projects', 'items', 'files', 'retainedItems'], offset)
    && keys(value, ['estimated', 'retained'], decimal)
}

// 设置回执可以含有损坏字段的只读说明；绝不从说明中拼装可保存的值。
function policySnapshot(value) {
  return nullable(policy)(value.active) && nullable(text)(value.activeIssue)
    && (policy(value.saved) || (value.saved === null && text(value.savedIssue) && policy(value.defaults)))
}

// 安全清理绑定宿主完成的盘点号，读取进度则使用独立的执行号。
const scan = { scanId: operationId }
const execution = { operationId }
// 旧扫描或旧清理结果都不能替换当前轮，明细页与进度必须逐一核对。
const matching = accepts => (value, request) => value.operationId === request.operationId && accepts(value)
const draft = { previewId: operationId }
const source = { source: validCacheSource }

// 仅支持分类的动作可以附加来源。省略时由宿主应用默认范围。
export const cache = {
  cacheScan: { fields: {}, reply: started },
  cacheStatus: { fields: execution, reply: matching(status), polling: true },
  cacheSummary: { fields: scan, optional: source, reply: summary, polling: true },
  cachePage: { fields: { ...scan, offset }, optional: source, reply: page(row), polling: true },
  cacheMembers: { fields: { ...scan, cursor: memberCursor }, reply: members, polling: true },
  cachePolicy: { fields: {}, reply: policySnapshot, polling: true },
  cacheSavePolicy: { fields: { policy }, reply: policySnapshot },
  cacheCleanSafe: { fields: scan, optional: source, reply: started },
  cacheCleanStatus: { fields: execution, reply: matching(cleanupStatus), polling: true },
  cacheCleanPage: { fields: { ...execution, offset }, reply: matching(page(cleanupRow)), polling: true },
  cachePreview: { fields: { ...scan, mode: validCleanupMode }, optional: source, reply: preview },
  cachePreviewAdd: { fields: { ...draft, ids: previewIds }, reply: preview },
  cacheCleanConfirm: { fields: { ...draft, confirmed: value => typeof value === 'boolean' }, reply: started },
  cacheAutoStatus: { fields: {}, reply: automaticStatus, polling: true },
}
