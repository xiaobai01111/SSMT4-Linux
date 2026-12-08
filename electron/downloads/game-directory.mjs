import { isAbsolute } from 'node:path'
import { validGameId } from '../shared/ipc.mjs'

// 协议中的任务编号按十进制字符串传递，不经 Number 转换，以免丢失 64 位精度。
export const positiveId = id => typeof id === 'string' && /^[1-9][0-9]{0,18}$/.test(id)
  && (id.length < 19 || id <= '9223372036854775807')
// 渠道与画质是清单中的不透明选择键，不用它们构造文件名、命令或地址。
export const choice = value => typeof value === 'string' && Buffer.byteLength(value) <= 256 && !/\p{Cc}/u.test(value)
const absolutePath = value => typeof value === 'string' && isAbsolute(value)
const updateToken = value => typeof value === 'string' && /^[a-f0-9]{32}$/.test(value)
const count = value => Number.isSafeInteger(value) && value >= 0
const updatePageSize = 100
const updatePhases = new Set(['checking', 'ready', 'applying', 'interrupted', 'complete', 'failed'])

// 原生选择器提交游戏根，入口留空用发布路径；显式入口不得指向根外。
function relativeEntry(value) {
  return typeof value === 'string' && !/[\\:\p{Cc}]/u.test(value)
    && (value === '' || value.split('/').every(part => part !== '' && part !== '.' && part !== '..'))
}

export function bindDirectory(args) {
  const [op, gameId, root, channel, entry] = args
  return args.length === 5 && validGameId(gameId) && absolutePath(root) && !/\p{Cc}/u.test(root)
    && choice(channel) && relativeEntry(entry) ? { op, gameId, root, channel, entry } : null
}

function gameTask([op, gameId, jobId]) {
  return validGameId(gameId) && positiveId(jobId) ? { op, gameId, jobId } : null
}

// 卸载与校验绑定确认时的安装代次；不接收目录，不把数值强制转成字符串。
export function maintenance(args) {
  return args.length === 3 ? gameTask(args) : null
}

// 检查只能指定画质，渠道与真实目录由宿主重新读取登记。
export function checkDirectoryUpdate(args) {
  const quality = args[3]
  const target = gameTask(args)
  return target && args.length === 4 && choice(quality) ? { ...target, quality } : null
}

function frozenUpdate(args) {
  const token = args[3]
  const target = gameTask(args)
  return target && updateToken(token) ? { ...target, token } : null
}

// 确认和翻页只认冻结令牌，不接收 URL 或写入清单。
export function applyDirectoryUpdate(args) {
  return args.length === 4 ? frozenUpdate(args) : null
}

export function readDirectoryUpdate(args) {
  const offset = args[4]
  const target = frozenUpdate(args)
  return target && args.length === 5 && count(offset) && offset <= 0xffffffff ? { ...target, offset } : null
}

const repairWithPlan = new Set(['ready', 'applying', 'interrupted', 'complete'])
const repairWithoutPlan = new Set(['checking', 'publisherOnly', 'insufficientEvidence'])

function repairProgress(value, phase) {
  if (value === undefined) return true
  const stages = phase === 'checking' ? ['scanning'] : ['downloading', 'rechecking', 'writing', 'verifying']
  if (!value || !['checking', 'applying'].includes(phase) || !stages.includes(value.stage)
      || !count(value.completed) || !count(value.total) || value.completed > value.total) return false
  if (value.currentFile !== undefined && (!value.currentFile || !relativeEntry(value.currentFile))) return false
  return (value.fileBytes === undefined && value.fileSize === undefined)
    || (count(value.fileBytes) && count(value.fileSize) && value.fileBytes <= value.fileSize && Boolean(value.currentFile))
}

function validManagedRepair({ repair, installed }) {
  // 旧宿主可以不返回此功能；非空回执必须绑定当前安装，不能借旧任务的计划授权。
  if (repair == null) return true
  if (!positiveId(repair.jobId) || repair.jobId !== installed?.jobId || !absolutePath(installed.gameDir)
      || !choice(installed.channel) || !choice(installed.quality) || !updateToken(repair.token)) return false
  const { phase, version, missingFiles, downloadBytes, error, progress } = repair
  if ((error !== undefined && (typeof error !== 'string' || !error.trim())) || !repairProgress(progress, phase)) return false
  const noPlan = version === undefined && missingFiles === undefined && downloadBytes === undefined
  const plan = choice(version) && Boolean(version.trim()) && count(missingFiles) && count(downloadBytes)
  if (repairWithPlan.has(phase)) return plan && missingFiles > 0 && (phase === 'interrupted' || error === undefined)
  if (phase === 'healthy') return plan && missingFiles === 0 && downloadBytes === 0 && error === undefined
  if (repairWithoutPlan.has(phase)) return noPlan && (phase !== 'checking' || error === undefined)
  return (phase === 'failed' || phase === 'cancelled') && (noPlan || (plan && (missingFiles > 0 || downloadBytes === 0)))
}

export function validRepairFiles(request, value) {
  return validUpdateFiles(request, value) && value.items.every(item => item.kind === 'add')
}

// 离线仍有登记和路径；缺失字段不能解释成“未导入”或普通目录。
function validImport(value) {
  if (value === null) return true
  if (!value || !positiveId(value.jobId) || typeof value.associated !== 'boolean' || !choice(value.channel)) return false
  return [value.root, value.gameDir, value.prefix].every(absolutePath)
    && relativeEntry(value.entry) && (value.associated || value.entry !== '')
    && ['ready', 'offline', 'changed', 'missingEntry', 'accessDenied', 'unknown'].includes(value.state)
    && typeof value.prefixLauncher === 'boolean'
    && (value.windowsPath === null || (typeof value.windowsPath === 'string' && /^[a-z]:\\/i.test(value.windowsPath)))
}

// 检查中的空版本合法；状态只提供摘要，不包含目标树及下载数据。
function validDirectoryUpdate(value) {
  if (value === null) return true
  if (!value || !updateToken(value.token) || !updatePhases.has(value.phase)) return false
  return choice(value.quality) && typeof value.version === 'string' && [value.downloadBytes, value.added, value.replaced].every(count)
    && (value.error == null || typeof value.error === 'string')
    && (value.errorCode == null || (typeof value.errorCode === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(value.errorCode)))
}

export function validGameStatus({ gameId }, value) {
  return value.gameId === gameId && validImport(value.imported)
    && Array.isArray(value.importChannels) && value.importChannels.every(choice)
    && validDirectoryUpdate(value.externalUpdate)
    && validManagedRepair(value)
    && (value.error === null || (typeof value.error === 'string' && Boolean(value.error.trim())))
}

// 每页最多百条相对路径，尾页长度须与当前冻结计划的总数一致。
export function validUpdateFiles({ offset }, value) {
  if (!count(value.total) || !Array.isArray(value.items)) return false
  return value.items.length === Math.min(updatePageSize, Math.max(0, value.total - offset))
    && value.items.every(item => item?.path && relativeEntry(item.path) && (item.kind === 'add' || item.kind === 'replace'))
}
