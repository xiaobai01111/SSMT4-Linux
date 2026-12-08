// 页面仅能选择宿主发布过的角色标识，不能自行指定归档、SQL 或路径。
export const identifier = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
export const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i

// 只有普通对象进出协议：数组、空值和原型扩展都不是协议记录。
export const plain = value => value != null && Object.getPrototypeOf(value) === Object.prototype
export const exact = (value, keys) => plain(value) && Object.keys(value).length === keys.length
  && keys.every(key => Object.hasOwn(value, key))

export const rebuildActions = ['rebuild', 'rebuild-browser-profile']
export const browserOfflineCheck = 'check-browser-offline'
export const browserSourceCheck = 'check-browser-source'
const selectionActions = ['restore', 'accept', 'keep']
const singleActions = ['status', 'check', browserOfflineCheck, 'safe-repair', 'cancel', 'restart', 'history']

// 十进制文本不能转换为 Number，否则 i64 上界附近的不同任务号会舍入为同一个值。
const inJobRange = value => value.length < 19 || value <= '9223372036854775807'
const historyCursor = value => typeof value === 'string' && /^[1-9][0-9]{0,18}$/.test(value) && inJobRange(value)
const checkId = value => typeof value === 'string' && value.length === 36 && uuid.test(value)

export function installedGameKey(key) {
  if (typeof key !== 'string') return false
  const match = /^[a-z0-9_-]{1,96}\/([1-9][0-9]{0,18})$/.exec(key)
  return !!match && match[0] === key && inJobRange(match[1])
}

function selectionId(item) {
  if (!exact(item, ['id', 'action']) || !selectionActions.includes(item.action)) return null
  return item.id
}

function selectionItems(value, allowEmpty) {
  // 有界的固定长度 ID 保证选项序列化后不超过原生 stdin 的字节上限。
  if (!exact(value, ['reportId', 'items']) || !identifier(value.reportId) || !Array.isArray(value.items)) return null
  const { items } = value
  if (items.length > 8192 || (!allowEmpty && items.length === 0)) return null
  return items
}

function validSelection(value, action) {
  const items = selectionItems(value, action === 'rebuild')
  if (!items) return false
  const plan = action === 'plan'
  // 保留用户选项原序，拒绝重复角色，也拒绝稀疏数组中的空位。
  const seen = new Set()
  for (const item of items) {
    const id = plan ? selectionId(item) : item
    if (!identifier(id) || seen.has(id)) return false
    seen.add(id)
  }
  return true
}

function validateTriple(action, subject, reportId) {
  if (!identifier(reportId)) return false
  if (action === browserSourceCheck) return identifier(subject)
  return action === 'repair-game-evidence' && installedGameKey(subject)
}

function commandWithValue(action, value) {
  if (action === 'history') return historyCursor(value) ? [action, value] : null
  if (action === 'check') return checkId(value) ? [action] : null
  if (action !== 'plan' && !rebuildActions.includes(action)) return null
  return validSelection(value, action) ? [action] : null
}

export function metadataCommand(args) {
  const [action, value, reportId] = args
  // 参数个数必须精确；恢复正文另进 stdin，不让调用者改写命令行。
  if (args.length === 1) return singleActions.includes(action) ? [action] : null
  if (args.length === 3) return validateTriple(action, value, reportId) ? args : null
  return args.length === 2 ? commandWithValue(action, value) : null
}

// 只投影白名单中的展示值；普通 IPC 不透传业务载荷或嵌套对象。
export function fields(value, keys, arrays = []) {
  if (!plain(value)) throw new Error('元数据回执格式无效')
  return Object.fromEntries(keys.split(' ').filter(key => Object.hasOwn(value, key)).map(key => {
    const field = value[key]
    if (field === null || ['string', 'number', 'boolean'].includes(typeof field)) return [key, field]
    if (arrays.includes(key) && Array.isArray(field) && field.every(item => typeof item === 'string')) return [key, field]
    throw new Error('元数据回执格式无效')
  }))
}

export function isProfileOrigin(origin) {
  if (origin === 'file://') return true
  // 与原生来源标识一致：只准规范回环来源，不准站点、路径、查询或凭据。
  const url = typeof origin === 'string' ? URL.parse(origin) : null
  return url?.protocol === 'http:' && url.hostname === '127.0.0.1' && url.origin === origin
}
