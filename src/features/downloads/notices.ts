import { errorText, type DownloadJob } from '../../desktop/bridge.ts'

// 下载中心和安装器共用宿主代码；错误文本可能带目录或套接字细节，不作查表键。
// 操作冲突不需要解析原生文案，重试与任务状态仍由宿主回执决定。
const errorKeys: Record<string, string> = {
  DOWNLOAD_TIMEOUT: 'download.failure.timeout',
  DOWNLOAD_CONNECT: 'download.failure.connect',
  DOWNLOAD_NOT_READY: 'download.failure.notReady',
  DOWNLOAD_SHUTDOWN: 'download.failure.shutdown',
  DOWNLOAD_INVALID_ADDRESS: 'download.failure.invalidAddress',
  DOWNLOAD_INCOMPLETE_REPLY: 'download.failure.incompleteReply',
  DOWNLOAD_REPLY_TOO_LARGE: 'download.failure.replyTooLarge',
  DOWNLOAD_INVALID_REPLY: 'download.failure.invalidReply',
  DOWNLOAD_REQUEST_TOO_LARGE: 'download.failure.requestTooLarge',
  DOWNLOAD_START_HOST: 'download.failure.startHost',
  DOWNLOAD_INSTALL_STARTED: 'download.failure.installStarted',
  DOWNLOAD_INVALID_PHASE: 'download.failure.invalidPhase',
  DOWNLOAD_NO_LOCAL_PROTON: 'download.installer.noLocalProton',
  DOWNLOAD_NO_GRAPHICAL_SESSION: 'download.installer.noGraphicalSession',
  DOWNLOAD_MISSING_PATH: 'download.installer.missingPath',
  DOWNLOAD_NO_UMU: 'download.installer.noUmu',
  DOWNLOAD_RUNTIME_UNAVAILABLE: 'download.installer.runtimeUnavailable',
}

export function downloadErrorKey(code: unknown) {
  return typeof code === 'string' && Object.hasOwn(errorKeys, code) ? errorKeys[code] : undefined
}

// Error.cause 保留 IPC 回执，键只用于提示，原始原因继续进入诊断。
export function downloadFailureText(cause: unknown, fallback: string, t: (key: string) => string) {
  const reply = cause instanceof Error ? cause.cause : undefined
  const key = downloadErrorKey(reply && typeof reply === 'object' && 'errorCode' in reply ? reply.errorCode : undefined)
  return key ? t(key) : errorText(cause, fallback)
}

// 后台历史只为这一类远程 Mod 拒绝保存固定原因码，其他原生错误继续按原文显示。
export function downloadJobReason(job: DownloadJob, t: (key: string) => string) {
  if (job.kind === 'remoteMod' && job.error === 'MOD_WORKSPACE_BODY_CONFLICT') return t('download.remoteMod.bodyConflict')
  return job.error
}
