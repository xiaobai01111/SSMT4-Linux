import { downloadErrorKey } from '../downloads/notices.ts'
import type { GameDirectoryImport } from './installStatus.ts'

// 页面状态和宿主错误码共用提示；无法核验不等于文件缺失。
const importIssues = {
  offline: 'game.import.offlineHint',
  changed: 'game.import.changedHint',
  missingEntry: 'game.import.missingEntryHint',
  accessDenied: 'game.import.accessDeniedHint',
  runtimeMismatch: 'game.import.runtimeMismatchHint',
  unknown: 'game.import.unknownHint',
} satisfies Record<Exclude<GameDirectoryImport['state'], 'ready'>, string>

export function gameImportIssue(state?: GameDirectoryImport['state']) {
  return state && state !== 'ready' ? importIssues[state] : undefined
}

// 清理保留原部署和部分完成要分别呈现，后者需要读回实际状态。
const errorKeys: Record<string, string> = {
  GAME_PROFILE_UNAVAILABLE: 'game.profile.desktopSaveFailed',
  GAME_PREFIX_OPEN_FAILED: 'game.prefix.operationFailed',
  GAME_OR_PREFIX_BUSY: 'game.common.gameOrPrefixBusy',
  GAME_RULES_MOD_UNSUPPORTED: 'game.rules.middlewareUnsupported',
  GAME_IMPORT_ENTRY_REQUIRED: 'game.import.entryRequired',
  GAME_IMPORT_LAUNCHER_REQUIRED: 'game.import.launcherRequired',
  GAME_IMPORT_OFFLINE: importIssues.offline,
  GAME_IMPORT_CHANGED: importIssues.changed,
  GAME_IMPORT_MISSING_ENTRY: importIssues.missingEntry,
  GAME_IMPORT_ACCESS_DENIED: importIssues.accessDenied,
  GAME_IMPORT_RUNTIME_MISMATCH: importIssues.runtimeMismatch,
  GAME_IMPORT_STATUS_UNKNOWN: importIssues.unknown,
  MIGOTO_DEPLOYMENT_KEPT: 'migoto.cleanup.kept',
  MIGOTO_CLEANUP_PARTIAL: 'migoto.cleanup.partial',
  MOD_WORKSPACE_BODY_CONFLICT: 'migoto.workspace.bodyConflict',
}

// 即时 IPC 拒绝和已保存的维护结果共用代码；其他故障仍展示原始原因。
export function gameErrorKey(cause: unknown) {
  const reply: unknown = cause instanceof Error ? cause.cause : cause
  if (typeof reply !== 'object' || reply === null) return
  const { errorCode } = reply as { errorCode?: unknown }
  // 只翻译已登记的字符串代码，不把原型属性或其他异常数据当作翻译键。
  if (typeof errorCode === 'string' && Object.hasOwn(errorKeys, errorCode)) return errorKeys[errorCode]
  // 安装、校验和补件与下载中心共用连接，传输失败应使用同一组提示。
  return downloadErrorKey(errorCode)
}
