import { authorizedFrame, positiveId, validGameId } from '../frame.mjs'

// 页面仅能选择宿主发布过的角色标识，不能自行指定归档、SQL 或路径。
export const identifier = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
const uuidPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
export const uuid = value => typeof value === 'string' && uuidPattern.test(value)
// 窗口与浏览器写入票据须保持助手签发的规范小写，不能在匹配前替换大小写。
export const ticketId = id => uuid(id) && id === id.toLowerCase()

// 只有普通对象进出协议：数组、空值和原型扩展都不是协议记录。
export const plain = value => value != null && Object.getPrototypeOf(value) === Object.prototype
export const exact = (value, keys) => plain(value) && Object.keys(value).length === keys.length
  && keys.every(key => Object.hasOwn(value, key))

const payloads = ['plan', 'rebuild', 'rebuild-browser-profile']
export const browserOfflineCheck = 'check-browser-offline'
export const browserSourceCheck = 'check-browser-source'
const selectionActions = ['restore', 'accept', 'keep']
const singleActions = ['status', 'check', browserOfflineCheck, 'safe-repair', 'cancel', 'restart', 'history']

// 与游戏下载、安装通道共享十进制任务号校验，不把 i64 游标转成 Number。
function installedGameKey(key) {
  if (typeof key !== 'string') return false
  const parts = key.split('/', 3)
  return parts.length === 2 && validGameId(parts[0]) && positiveId(parts[1])
}

function validSelection(action, value) {
  // 只接收报告授权的标识和方向。项目数限制保证序列化的正文小于原生 stdin 预算。
  if (!exact(value, ['reportId', 'items']) || !identifier(value.reportId)) return false
  const { items } = value
  if (!Array.isArray(items) || items.length > 8192 || (!items.length && action !== 'rebuild')) return false
  const seen = new Set(), plan = action === 'plan'
  for (const item of items) {
    if (plan && (!exact(item, ['id', 'action']) || !selectionActions.includes(item.action))) return false
    const id = plan ? item.id : item
    if (!identifier(id) || seen.has(id)) return false
    seen.add(id)
  }
  return true
}

function commandWithValue(action, value) {
  if (action === 'history') return positiveId(value) && { query: [action, value] }
  if (action === 'check') return uuid(value) && { query: [action], token: value }
  // 不让调用方注入 argv；选择正文只走私有输入，检查令牌仅用于当前文档。
  if (!payloads.includes(action) || !validSelection(action, value)) return null
  return { query: [action], input: JSON.stringify(value) }
}

export function metadataCommand(args) {
  const [action, value, reportId] = args
  if (args.length === 1) return singleActions.includes(action) && { query: args }
  if (args.length === 2) return commandWithValue(action, value)
  if (args.length !== 3 || !identifier(reportId)) return null
  const allowed = action === browserSourceCheck ? identifier(value) : action === 'repair-game-evidence' && installedGameKey(value)
  return allowed && { query: args }
}

// 只投影白名单中的展示值；普通 IPC 不透传业务载荷或嵌套对象。
export function fields(value, keys, arrays = []) {
  if (!plain(value)) throw new Error('元数据回执格式无效')
  return Object.fromEntries(keys.split(' ').filter(key => Object.hasOwn(value, key)).map(key => {
    const field = value[key]
    if (arrays.includes(key)) {
      if (Array.isArray(field) && field.every(item => typeof item === 'string')) return [key, field]
    } else if (field === null || ['string', 'number', 'boolean'].includes(typeof field)) return [key, field]
    throw new Error('元数据回执格式无效')
  }))
}

export function isProfileOrigin(origin) {
  if (origin === 'file://') return true
  // 与原生来源标识一致：只准规范回环来源，不准站点、路径、查询或凭据。
  const url = typeof origin === 'string' ? URL.parse(origin) : null
  return url?.protocol === 'http:' && url.hostname === '127.0.0.1' && url.origin === origin && url.port !== '0'
}

// 导航一开始即撤销旧文档的私有票据，取消导航也不能把旧确认交给新请求。
export function documentPermit(contents, page, revoke) {
  let generation = 0, navigating = false
  function invalidate() {
    generation++
    revoke()
  }
  contents.on('did-start-navigation', (event, _url, samePage, mainFrame) => {
    if (!(event.isMainFrame ?? mainFrame) || (event.isSameDocument ?? event.isInPlace ?? samePage)) return
    navigating = true
    invalidate()
  })
  contents.on('did-navigate', () => { navigating = false })
  contents.on('did-stop-loading', () => { navigating = false })
  contents.on('render-process-gone', invalidate)
  contents.once('destroyed', invalidate)
  // 系统选择器、原生请求和回执投递都可能跨过一次完整导航。
  return event => {
    const atRequest = generation
    return () => !navigating && atRequest === generation && !contents.isDestroyed() && authorizedFrame(contents, page, event)
  }
}

// 后端授权与该次读取的快照绑定，先校验回执，再转交宿主重启信号。
export async function restartReply(reply, project, restart) {
  if (!exact(reply, ['restart', 'value']) || typeof reply.restart !== 'boolean') throw new Error('重启回执无效')
  const value = project(reply.value)
  if (reply.restart) await restart()
  return value
}

// 只列出 IPC 向页面公开的字段。恢复资格、依赖关系与各项结算均由原生报告确定。
const itemFields = 'id kind key state fields generation actions reason source needsConfiguration repairableGameEvidence receiptGroup receiptState'
const consistencyStates = ['healthy', 'attention', 'waiting', 'pendingPlan', 'partialPrivate', 'empty']
const itemArrays = ['fields', 'actions', 'needsConfiguration']
const statusFields = 'reportId directory startedAt closedAt interrupted clean mode pending resourcePending rebuiltAt browserProfileRebuiltAt'

// 仅校验宿主提供的操作目标格式。资格与来源归属由 Rust 在执行时再次核实。
function gameTarget(value) {
  const { game, job } = fields(value, 'game job')
  if (!validGameId(game) || !positiveId(job)) throw new Error('游戏核对标识无效')
  return { game, job }
}

// 旧版回执可能省略这些可选字段，存在时禁止传送路径或对象。
function browserFlags(row) {
  for (const key of ['browserOffline', 'unobservedBrowser']) {
    if (Object.hasOwn(row, key) && row[key] !== true) throw new Error('浏览器复查标记无效')
  }
  if (Object.hasOwn(row, 'browserSource') && !identifier(row.browserSource)) throw new Error('浏览器复查标识无效')
}

function publicItem(item) {
  const row = fields(item, itemFields + ' browserSource browserOffline unobservedBrowser', itemArrays)
  browserFlags(row)
  if (Object.hasOwn(item, 'verifyGame')) row.verifyGame = gameTarget(item.verifyGame)
  return row
}

function browserRow(item) {
  const row = fields(item, 'id origin kind reason')
  // 即使原生回执损坏，也不能把带凭据、路径或外部站点的网址作为来源交给页面。
  if (row.origin !== null && !isProfileOrigin(row.origin)) throw new Error('浏览器档案来源无效')
  return row
}

function planProgress(value) {
  const progress = fields(value, 'scope phase settledAt')
  // 只透传原因键，系统错误和内部路径不得进入这个字段。
  if (typeof value.blocker === 'string' && /^dataRecovery\.reason\.[a-zA-Z0-9]+$/.test(value.blocker)) progress.blocker = value.blocker
  progress.items = value.items.map(item => fields(item, 'kind key verified privateFieldsUnverified source'))
  return progress
}

// 整库和浏览器重建使用不同的预览字段；两者都不能携带备份值和文件见证。
function rebuild(value) {
  const preview = fields(value, 'blocker schemaOnly')
  preview.items = value.items.map(row => fields(row,
    'id kind key status needsConfiguration reason game requires runtimeRefs', ['needsConfiguration', 'runtimeRefs']))
  return preview
}

const receipt = items => items.map(item => fields(item, 'number kind outcome'))
const projections = {
  planProgress,
  rebuild,
  browserProfileRebuild: value => ({ ...fields(value, 'blocker'), items: value.items.map(browserRow) }),
  databaseRebuildReceipt: receipt,
  browserProfileRebuildReceipt: receipt,
}

function publicStatus(value) {
  const status = fields(value, statusFields)
  if (typeof status.pending !== 'boolean' || !['normal', 'recovery'].includes(status.mode)) throw new Error('元数据状态回执无效')
  if (status.resourcePending !== undefined && typeof status.resourcePending !== 'boolean') throw new Error('元数据复查标记无效')
  if (Object.hasOwn(value, 'consistency')) {
    if (!consistencyStates.includes(value.consistency)) throw new Error('元数据一致性回执无效')
    status.consistency = value.consistency
  }
  status.items = value.items.map(publicItem)
  for (const [key, project] of Object.entries(projections)) {
    if (value[key] != null) status[key] = project(value[key])
  }
  return status
}

function safeRepairReply(value) {
  const { outcome } = value
  // 只有带报告的协议帧可附正文，私有修复依据不在投影内。
  if (['pending', 'protected'].includes(outcome)) return { outcome }
  if (outcome === 'unavailable') return { outcome, report: publicStatus(value.report) }
  if (!['repaired', 'noChange'].includes(outcome)) throw new Error('安全修复回执无效')
  return { ...fields(value, 'outcome reportRebuilt headResults unverifiedHeadResults'), report: publicStatus(value.report) }
}

export function browserCheckReply({ outcome, report }) {
  if (['checked', 'partial'].includes(outcome)) return { outcome, report: publicStatus(report) }
  if (['busy', 'unavailable'].includes(outcome) && report === undefined) return { outcome }
  throw new Error('浏览器检查回执无效')
}

export function publicReply(action, value) {
  if (action === browserOfflineCheck) return browserCheckReply(value)
  if (action === 'safe-repair') return safeRepairReply(value)
  // 历史只供查看，不交付原任务参数；游标是文本，不重排或转为数字。
  if (action === 'history') return {
    ...fields(value, 'nextCursor'),
    rows: value.rows.map(row => fields(row, 'cursor kind key jobId status hidden updatedMs subjectKind runId action revision stageCount retryOf subjectId')),
  }
  return publicStatus(value)
}

export function metadataFailure(action, reply, error) {
  // 所有操作共用同一份错误字段白名单，过期重建等回执也不能把私有地址带给页面。
  const result = fields(reply, 'error errorCode operationId')
  if (!result.operationId && error?.operationId) result.operationId = error.operationId
  if (action === 'repair-game-evidence' && reply.errorCode === 'METADATA_GAME_EVIDENCE_PARTIAL') {
    const completed = reply.errorParams?.completed
    if (typeof completed === 'string' && /^[0-2]$/.test(completed)) result.errorParams = { completed }
  }
  return result
}
