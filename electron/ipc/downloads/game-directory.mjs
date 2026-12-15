import { isAbsolute } from 'node:path'
import { validVersionKind } from '../../../src/shared/downloads.ts'
import { positiveId, validGameId, validReleaseId } from '../frame.mjs'
import { stableKey, grantField } from '../library/remote-mods.mjs'

const text = value => typeof value === 'string'
const choice = value => text(value) && Buffer.byteLength(value) <= 256 && !/\p{Cc}/u.test(value)
const absolutePath = value => text(value) && isAbsolute(value) && !/\p{Cc}/u.test(value)
const digest = value => text(value) && /^[a-f0-9]{64}$/.test(value)
const token = value => text(value) && /^[a-f0-9]{32}$/.test(value)
const count = value => Number.isSafeInteger(value) && value >= 0
const attachment = value => Number.isSafeInteger(value) && value > 0

// 相对入口不能携带盘符、向上跳转或控制字符，空串保留给宿主解析。
function relativeEntry(value) {
  return text(value) && !/[\\:\p{Cc}]/u.test(value)
    && (value === '' || value.split('/').every(part => part !== '' && part !== '.' && part !== '..'))
}

// 下面只验证回执字段的线上类型，安装代次、阶段和进度之间的关系由宿主核对。
function validImport(value) {
  if (value === null) return true
  return positiveId(value?.jobId) && typeof value.associated === 'boolean' && choice(value.channel)
    && [value.root, value.gameDir, value.prefix].every(absolutePath) && relativeEntry(value.entry)
    && text(value.state) && typeof value.prefixLauncher === 'boolean'
    && (value.windowsPath === null || (text(value.windowsPath) && /^[a-z]:\\/i.test(value.windowsPath)))
}

// 更新摘要中的错误码是字符串常量。拒绝数组或带参数的对象。
function update(value) {
  return value === null || (token(value?.token) && text(value.phase) && choice(value.quality) && text(value.version)
    && [value.downloadBytes, value.added, value.replaced].every(count) && (value.error == null || text(value.error))
    && (value.errorCode == null || (text(value.errorCode) && /^[A-Z][A-Z0-9_]{0,63}$/.test(value.errorCode))))
}

function validGameStatus(value, { gameId }) {
  const { repair } = value
  return value.gameId === gameId && validImport(value.imported) && update(value.externalUpdate)
    && Array.isArray(value.importChannels) && value.importChannels.every(choice)
    && (repair == null || (positiveId(repair.jobId) && token(repair.token) && text(repair.phase)))
    && (value.error === null || (text(value.error) && Boolean(value.error.trim())))
}

function validFiles(value) {
  // 不把绝对路径或越界入口交给页面，即使另一端发来了可解析的 JSON。
  return count(value.total) && Array.isArray(value.items)
    && value.items.every(item => item?.path && relativeEntry(item.path) && text(item.kind))
}

// 仅核对回执中的传输类型。旧宿主可能省略操作或远程附件标识。
const actions = ['pause', 'resume', 'cancel', 'reviewInstaller']
function validActions(value) {
  return value === undefined || (Array.isArray(value) && value.every(action => actions.includes(action)))
}

// 与请求复用六个公开字段，禁止将临时许可或其他字段作为附件关联转交。
function validAttachment(target) {
  if (target === undefined) return true
  const fields = ['game', 'task', 'workspace', 'provider', 'item', 'file']
  return target && Object.getPrototypeOf(target) === Object.prototype && Object.keys(target).length === fields.length
    && fields.every(field => Object.hasOwn(target, field) && remote[field](target[field]))
}

function job(value) {
  return positiveId(value?.jobId) && typeof value.phase === 'string'
    && !Object.hasOwn(value, 'grant') && validActions(value.actions) && validAttachment(value.remoteMod)
    && (value.kind === undefined || typeof value.kind === 'string')
    && (value.releaseId === undefined || typeof value.releaseId === 'string')
    && (value.destinationPath === undefined || (typeof value.destinationPath === 'string' && isAbsolute(value.destinationPath)))
}

// 回执必须属于发出请求的任务，轮询还需核对这次运行标识。
function receipt(value, { jobId, runId }) {
  return value.jobId === jobId && positiveId(value.runId) && (runId === undefined || value.runId === runId)
    && typeof value.action === 'string' && typeof value.phase === 'string'
}

function validList(value, { scope }) {
  // 大整数标识以十进制文本传输，不能在桥上被舍入或隐式转换。
  return Array.isArray(value.items) && value.items.every(job) && (value.nextCursor === null || positiveId(value.nextCursor))
    && (scope === 'active' || (typeof value.historyRevision === 'string' && /^(?:0|[1-9][0-9]*)$/.test(value.historyRevision)))
}

// 同一安装代次的维护命令核对原任务号，新入队的启动器则返回独立任务号。
const sameJob = (value, { jobId }) => job(value) && value.jobId === jobId
const details = (value, { jobId }) => value.jobId === jobId && Array.isArray(value.runtimes)
const rules = value => text(value.revision) && Array.isArray(value.rules)
const acknowledged = value => value.ok === true
const task = { jobId: positiveId }
const game = { gameId: validGameId }
const installation = { ...game, ...task }
const plan = { ...installation, token }
const files = { fields: { ...plan, offset: n => count(n) && n <= 0xffffffff }, reply: validFiles, polling: true }
const control = { fields: task, reply: sameJob }
const maintenance = { fields: installation, reply: sameJob }
const verifyGame = { fields: installation, reply: receipt }

// 附件只接受公开编号。可选许可随本次请求交给宿主验证，省略值不写入 JSON。
const remote = {
  game: validGameId, task: positiveId, workspace: stableKey,
  provider: stableKey, item: attachment, file: attachment,
  name: value => text(value) && value.trim() && Buffer.byteLength(value) <= 512 && !/\p{Cc}/u.test(value),
}
const scope = value => value === 'active' || value === 'history'

// 每个动作在对应通道上只登记一次字段和回执；任务状态与实际执行资格由原生服务核对。
export const downloads = {
  get: { ...control, polling: true }, pause: control, resume: control, cancel: control,
  installerDetails: { fields: task, reply: details, polling: true },
  confirmInstaller: { fields: { ...task, runtimeKey: digest }, reply: sameJob },
  clearHistory: { fields: {}, reply: null },
  list: { fields: { scope }, optional: { cursor: positiveId }, reply: validList, polling: true },
  enqueue: { fields: { kind: validVersionKind, releaseId: validReleaseId }, reply: job },
  enqueueLoaderRelease: { fields: { source: validGameId, version: validReleaseId }, reply: job },
  enqueueRemoteMod: { fields: remote, optional: { grant: grantField }, reply: job },
  gameStatus: { fields: game, reply: validGameStatus, polling: true },
  enqueueGame: { fields: { ...game, channel: choice, quality: choice }, reply: job },
  bindGameDirectory: { fields: { ...game, root: absolutePath, channel: choice, entry: relativeEntry }, reply: acknowledged },
  forgetGameDirectory: { fields: installation, reply: acknowledged },
  checkGameDirectoryUpdate: { fields: { ...installation, quality: choice }, reply: acknowledged },
  applyGameDirectoryUpdate: { fields: plan, reply: acknowledged }, gameDirectoryUpdateFiles: files,
  repairPreview: { fields: installation, reply: acknowledged }, repairApply: { fields: plan, reply: acknowledged },
  repairCancel: { fields: plan, reply: acknowledged }, repairFiles: files,
  previewRules: { fields: installation, reply: rules },
  applyRules: { fields: { ...installation, revision: digest }, reply: sameJob }, restoreRules: maintenance,
  verifyGame, uninstallGame: maintenance, enqueueLauncherInstaller: { fields: installation, reply: job },
}

// 恢复窗口不能借校验通道提交其他下载和维护命令。
export const verification = {
  verifyGame,
  gameVerificationStatus: { fields: { ...installation, runId: positiveId }, reply: receipt, polling: true },
}
