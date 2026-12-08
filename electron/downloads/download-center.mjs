import { bindOperation } from '../shared/business-ipc.mjs'
import { drainNativeLog } from '../shared/native-log.mjs'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createConnection } from 'node:net'
import { isAbsolute } from 'node:path'
import { helperPath } from '../shared/helper.mjs'
import { validGameId } from '../shared/ipc.mjs'
import { cacheRequest, validCacheReply } from './cache-management.mjs'
// 导入目录和外部更新共用任务、渠道选择键与正文路径的原生协议。
import { applyDirectoryUpdate, bindDirectory, checkDirectoryUpdate, choice, maintenance, positiveId, readDirectoryUpdate,
  validGameStatus, validRepairFiles, validUpdateFiles } from './game-directory.mjs'

// Rust 把换行也计入上限；不接受截断的 JSON，即使截断处恰好可以解析。
const requestLimit = 4096
const replyLimit = 1024 * 1024
const kinds = new Set(['proton', 'dxvk', 'vkd3d'])
const controls = new Set(['get', 'pause', 'resume', 'cancel', 'installerDetails'])
// 与 Rust catalog::valid_id 共用契约；库操作和下载入口都不接受路径。
export const validReleaseId = id => typeof id === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._+-]{0,127}$/.test(id)

function gameRequest(args) {
  const [op, id, channel, quality] = args
  if (!validGameId(id)) return null
  if (op === 'gameStatus') return args.length === 2 ? { op, gameId: id } : null
  if (args.length !== 4 || !choice(channel) || !choice(quality)) return null
  return { op, gameId: id, channel, quality }
}

function confirmation(args) {
  const [op, jobId, runtimeKey] = args
  // Proton 目录只由宿主扫描；页面提交发现时返回的摘要，执行前再比对。
  if (args.length !== 3 || !positiveId(jobId) || typeof runtimeKey !== 'string') return null
  return /^[a-f0-9]{64}$/.test(runtimeKey) ? { op, jobId, runtimeKey } : null
}

function applyRules(args) {
  const base = maintenance(args.slice(0, 3))
  const revision = args[3]
  // 页面只回传预览时取得的修订，路径和规则始终由宿主重读。
  return base && args.length === 4 && typeof revision === 'string' && /^[a-f0-9]{64}$/.test(revision)
    ? { ...base, revision } : null
}

function listRequest(scope, cursor, count) {
  if (!['active', 'history'].includes(scope)) return null
  if (count === 2) return { op: 'list', scope }
  return count === 3 && positiveId(cursor) ? { op: 'list', scope, cursor } : null
}

function enqueueRequest(args) {
  const [op, key, version] = args
  if (args.length !== 3 || !validReleaseId(version)) return null
  // 3DMigoto 的来源由宿主查活动清单并解析附件，不接受页面给的 URL。
  if (op === 'enqueueMigoto') return validGameId(key) ? { op, source: key, version } : null
  return kinds.has(key) ? { op, kind: key, releaseId: version } : null
}

function remoteModRequest(args) {
  const [op, game, task, provider, item, file, name, grant] = args
  if (args.length < 7 || args.length > 8 || !validGameId(game) || !positiveId(task)) return null
  if (!['gamebanana', 'nexus'].includes(provider) || ![item, file].every(id => Number.isSafeInteger(id) && id > 0)) return null
  if (typeof name !== 'string' || !name.trim() || Buffer.byteLength(name) > 512 || /\p{Cc}/u.test(name)) return null
  // 许可只进宿主套接字，不能由页面指定 CDN 或交给运行库任务持久化。
  if (grant !== undefined && !(provider === 'nexus' && typeof grant === 'string'
    && grant.startsWith('nxm://') && Buffer.byteLength(grant) <= 2048)) return null
  return { op, game, task, provider, item, file, name, grant }
}

// 各动作在分派表中绑定参数契约，不把页面给出的对象直接传给宿主。
const requestDecoders = new Map([
  ['enqueue', enqueueRequest], ['enqueueMigoto', enqueueRequest],
  ['enqueueRemoteMod', remoteModRequest],
  ['gameStatus', gameRequest], ['enqueueGame', gameRequest], ['confirmInstaller', confirmation],
  ['bindGameDirectory', bindDirectory], ['forgetGameDirectory', maintenance],
  ['checkGameDirectoryUpdate', checkDirectoryUpdate], ['applyGameDirectoryUpdate', applyDirectoryUpdate],
  ['gameDirectoryUpdateFiles', readDirectoryUpdate],
  ['repairPreview', maintenance], ['repairApply', applyDirectoryUpdate], ['repairCancel', applyDirectoryUpdate],
  ['repairFiles', readDirectoryUpdate],
  ['previewRules', maintenance], ['applyRules', applyRules], ['restoreRules', maintenance],
  ['enqueueLauncherInstaller', maintenance],
  ['verifyGame', maintenance], ['uninstallGame', maintenance],
])

function requestFor(args) {
  // 游标只能省略，显式 null、额外参数或由页面拼出的对象都不进入套接字。
  const [op, first, second] = args
  const count = args.length
  // 清空只能是独立的无参操作，额外字段可能意味着页面只想清某个筛选范围。
  if (op === 'clearHistory') return count === 1 ? { op } : null
  const decode = requestDecoders.get(op)
  if (decode) return decode(args)
  if (controls.has(op) && count === 2 && positiveId(first)) return { op, jobId: first }
  return op === 'list' ? listRequest(first, second, count) : null
}

// 恢复窗口只需发起只读文件校验或读取精确回执，不依赖通用的下载/卸载权限。
function verificationRequest(args) {
  const [op, gameId, jobId, runId] = args
  if (op === 'verifyGame') return maintenance(args)
  return op === 'gameVerificationStatus' && args.length === 4 && validGameId(gameId) && positiveId(jobId) && positiveId(runId)
    ? { op, gameId, jobId, runId } : null
}

class DownloadServiceError extends Error {
  constructor(errorCode, message, options) {
    super(message, options)
    this.errorCode = errorCode
  }
}

function invalidReply() {
  return new DownloadServiceError('DOWNLOAD_INVALID_REPLY', '下载中心回执格式无效。')
}

function readFrame(stream, limit, timeout) {
  return new Promise((resolve, reject) => {
    const parts = []
    let length = 0
    const timer = setTimeout(() => fail(new DownloadServiceError('DOWNLOAD_TIMEOUT', '下载中心响应超时。')), timeout)
    function cleanup() {
      clearTimeout(timer)
      stream.off('data', data).off('end', end).off('error', error).off('close', end)
    }
    function fail(reason) { cleanup(); reject(reason) }
    function end() { fail(new DownloadServiceError('DOWNLOAD_INCOMPLETE_REPLY', '下载中心回执不完整。')) }
    function error(cause) { fail(new DownloadServiceError('DOWNLOAD_CONNECT', '无法连接下载中心。', { cause })) }
    function data(part) {
      length += part.length
      if (length > limit) return fail(new DownloadServiceError('DOWNLOAD_REPLY_TOO_LARGE', '下载中心回执过长。'))
      // 按原始字节计数，完整帧才解码；中文字符可能横跨两个 data 事件。
      parts.push(part)
      const newline = part.indexOf(10)
      if (newline === -1) return
      if (newline !== part.length - 1) return fail(invalidReply())
      cleanup()
      try { resolve(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(parts, length)))) }
      catch { reject(invalidReply()) }
    }
    stream.on('data', data).once('end', end).once('error', error).once('close', end)
  })
}

function job(value) {
  return positiveId(value?.jobId) && typeof value.phase === 'string'
}

function launcherInstallerReply({ gameId, jobId }, value) {
  if (!job(value) || value.kind !== 'launcherInstaller' || typeof value.releaseId !== 'string') return false
  const [game, installation, digest, extra] = value.releaseId.split(':')
  // 安装号约束渠道，下载号用于控制传输。不能拿原游戏任务冒充已受理的下载。
  return game === gameId && installation === jobId && extra === undefined && /^[a-f0-9]{64}$/.test(digest)
    && value.jobId !== jobId && typeof value.destinationPath === 'string' && isAbsolute(value.destinationPath)
}

function validTask(request, value) {
  if (request.op === 'enqueueLauncherInstaller') return launcherInstallerReply(request, value)
  // 有指定任务的回执必须匹配请求，不能把其他任务的状态返回给当前操作。
  if (request.jobId !== undefined && value.jobId !== request.jobId) return false
  if (request.op === 'enqueueMigoto' && (value.kind !== 'migoto' || value.releaseId !== `${request.source}:${request.version}`))
    return false
  if (request.op === 'enqueueRemoteMod') {
    const { game, task, provider, item, file } = request
    return job(value) && value.kind === 'remoteMod' && value.releaseId === `${game}:${task}:${provider}:${item}:${file}`
  }
  return request.op === 'installerDetails' ? Array.isArray(value.runtimes) : job(value)
}

function validVerification({ jobId, runId }, value) {
  if (value.jobId !== jobId || value.action !== 'verify' || !positiveId(value.runId)) return false
  if (runId === undefined) return value.phase === 'running'
  if (value.runId !== runId) return false
  if (value.phase === 'complete') return Number.isSafeInteger(value.verifiedFiles) && value.verifiedFiles >= 0
  return value.phase === 'running' || value.phase === 'failed' || value.phase === 'interrupted'
}

function validList(scope, value) {
  if (!Array.isArray(value.items) || !value.items.every(job) || (value.nextCursor !== null && !positiveId(value.nextCursor))) return false
  // 比较分页世代依赖规范十进制文本，不能把旧宿主缺失的字段当作世代零。
  return scope === 'active' || (typeof value.historyRevision === 'string' && /^(?:0|[1-9][0-9]*)$/.test(value.historyRevision))
}

// 非任务回执逐项声明类型；只有已知任务操作才使用通用的阶段投影。
// 只有宿主显式受理才通过；冻结计划在 gameStatus 中另行查询。
const directoryChanged = (_request, value) => value.ok === true
const objectReplies = new Map([
  ['gameStatus', validGameStatus], ['bindGameDirectory', directoryChanged], ['forgetGameDirectory', directoryChanged],
  ['checkGameDirectoryUpdate', directoryChanged], ['applyGameDirectoryUpdate', directoryChanged],
  ['gameDirectoryUpdateFiles', validUpdateFiles],
  ['repairPreview', directoryChanged], ['repairApply', directoryChanged], ['repairCancel', directoryChanged],
  ['repairFiles', validRepairFiles],
  ['previewRules', (_request, value) => typeof value.revision === 'string' && Array.isArray(value.rules)],
  ['list', ({ scope }, value) => validList(scope, value)],
  ['verifyGame', validVerification], ['gameVerificationStatus', validVerification],
])

function validValue(request, value) {
  if (request.op.startsWith('cache')) return validCacheReply(request, value)
  if (request.op === 'clearHistory') return value === null
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  const check = objectReplies.get(request.op) ?? validTask
  return check(request, value)
}

function readError(reply, operationId) {
  if (typeof reply.error !== 'string' || !reply.error.trim() || Object.hasOwn(reply, 'value')) {
    throw invalidReply()
  }
  const failure = { error: reply.error }
  if (typeof reply.errorCode === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(reply.errorCode)) {
    failure.errorCode = reply.errorCode
    if (reply.errorParams && typeof reply.errorParams === 'object' && !Array.isArray(reply.errorParams)) failure.errorParams = reply.errorParams
  }
  // 只信任当前请求的原生审计标记，不允许旧编号抑制本次故障。
  if (operationId && reply.operationId === operationId) failure.operationId = operationId
  return failure
}

async function exchange(socket, request, operationId) {
  const frame = JSON.stringify(operationId ? { operationId, request } : request) + '\n'
  if (Buffer.byteLength(frame) > requestLimit) throw new DownloadServiceError('DOWNLOAD_REQUEST_TOO_LARGE', '下载中心请求过长。')
  const stream = createConnection({ path: socket })
  try {
    // 请求发送后半关闭写端；读端仍等待自己的唯一回执。
    const reading = readFrame(stream, replyLimit, 2000)
    stream.end(frame)
    const reply = await reading
    if (reply && Object.hasOwn(reply, 'error')) return readError(reply, operationId)
    if (validValue(request, reply?.value)) return { value: reply.value }
    throw invalidReply()
  } finally { stream.destroy() }
}

// 轮询与翻页只在失败或恢复时留下操作日志，主动扫描和保存仍单独关联诊断号。
const polling = new Set([
  'list', 'get', 'gameStatus', 'installerDetails', 'cacheStatus', 'cacheSummary', 'cachePage', 'cachePolicy', 'cacheCleanStatus',
  'cacheAutoStatus', 'cacheCleanPage',
  'cacheMembers', 'gameDirectoryUpdateFiles', 'repairFiles',
  'gameVerificationStatus',
])

function expiredCacheRead(op, code) {
  return op.startsWith('cache') && (code === 'CACHE_SCAN_EXPIRED' || code === 'CACHE_CLEANUP_EXPIRED')
}

function statusFailure(reply) {
  if (!reply.value) return reply
  // 状态查到了但部分安装信息不可用；保留快照，诊断号属于其中的故障。
  const { value, ...failure } = reply
  return { value: { ...value, ...failure } }
}

function requestOperation(request, dispatchRequest) {
  const read = polling.has(request.op)
  const status = request.op === 'gameStatus'
  return {
    module: 'download_center', event: request.op, code: 'DOWNLOAD_IPC', taskId: request.jobId, gameId: request.gameId,
    polling: read, quiet: true, failure: error => ({ message: error.message }),
    skip: reply => reply.errorCode === 'DOWNLOAD_SHUTDOWN' || (read && expiredCacheRead(request.op, reply.errorCode)),
    onFailure: status ? statusFailure : undefined,
    async run(id) {
      // 写命令在 Rust 分派时记账，轮询不发操作号，避免每次刷新都在后端写 INFO。
      const reply = await dispatchRequest(request, read ? undefined : id)
      return status && reply.value?.error ? { ...reply, error: reply.value.error } : reply
    },
  }
}

// 迁移和任务对账可能长于普通查询，首帧使用单独的启动时限。
async function readySocket(stream) {
  const first = await readFrame(stream, requestLimit, 30_000)
  if (typeof first?.socket !== 'string' || !isAbsolute(first.socket)) throw new DownloadServiceError('DOWNLOAD_NOT_READY', '下载中心未就绪。')
  return first.socket
}

function stoppedReply() {
  return { error: '下载中心正在关闭。', errorCode: 'DOWNLOAD_SHUTDOWN' }
}

export function downloadCenter(root, writer, available = true) {
  let child, closed, drained
  let stopping = false
  async function start() {
    const inherited = process.env.SSMT4_PROTON_SOCKET
    if (inherited !== undefined) {
      // 即使继承地址失效也不另起助手争抢存储锁。
      if (!isAbsolute(inherited)) throw new DownloadServiceError('DOWNLOAD_INVALID_ADDRESS', '下载中心地址无效。')
      return inherited
    }
    // 标准输入持有宿主的生命周期。独立进程组避免终端信号中断正在收尾的安装。
    child = spawn(helperPath(root), ['download-center-host'], { cwd: root, detached: true, env: writer ? { ...process.env, SSMT4_NATIVE_LOG_PIPE: '1' } : process.env, stdio: ['pipe', 'pipe', writer ? 'pipe' : 'inherit'] })
    if (writer) drained = drainNativeLog(child.stderr, event => writer.native(event))
    // 启动失败时保留 ENOENT/EACCES 等系统状态，不当作就绪帧被截断。
    closed = new Promise(resolve => child.once('close', code => resolve(code === 0)))
    try { await once(child, 'spawn') } catch (cause) { throw new DownloadServiceError('DOWNLOAD_START_HOST', '无法启动下载中心。', { cause }) }
    return readySocket(child.stdout)
  }
  // 在应用启动时开始恢复，不以打开页面或首次轮询为条件。启动失败由合法请求读取。
  const ready = available ? start().then(socket => ({ socket }), error => {
    child?.stdin.end()
    return { error }
  }) : Promise.resolve({ error: new DownloadServiceError('DOWNLOAD_NOT_READY', '下载中心未就绪，请在异常处理页核对业务数据。') })
  async function dispatchRequest(request, id) {
    if (stopping) return stoppedReply()
    const endpoint = await ready
    if (stopping) return stoppedReply()
    if (endpoint.error) throw endpoint.error
    return exchange(endpoint.socket, request, id)
  }
  return {
    bind(contents, page) {
      // 独立白名单共享当前窗口授权和同一个宿主。
      const bind = (channel, decode) => bindOperation(contents, { page, channel }, (_event, ...args) => {
        const request = decode(args)
        return request ? requestOperation(request, dispatchRequest) : null
      })
      bind('ssmt4:downloads', requestFor)
      bind('ssmt4:cache', cacheRequest)
      bind('ssmt4:game-verification', verificationRequest)
    },
    async shutdown() {
      // 仅自建宿主由本应用送 EOF；Rust 外层宿主自行排空工作线程。
      stopping = true
      child?.stdin.end()
      const success = await closed
      await drained
      return success ?? true
    },
  }
}
