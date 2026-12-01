const errorKeys: Record<string, string> = {
  GAME_OR_PREFIX_BUSY: 'game.common.gameOrPrefixBusy',
  GAME_RULES_MOD_UNSUPPORTED: 'game.rules.middlewareUnsupported',
  GAME_IMPORT_ENTRY_REQUIRED: 'game.import.entryRequired',
  GAME_IMPORT_LAUNCHER_REQUIRED: 'game.import.launcherRequired',
}

// 即时 IPC 拒绝和已保存的维护结果共用代码；其他故障仍展示原始原因。
export function gameErrorKey(cause: unknown) {
  const reply: unknown = cause instanceof Error ? cause.cause : cause
  if (typeof reply !== 'object' || reply === null) return
  const { errorCode } = reply as { errorCode?: unknown }
  // 只翻译已登记的字符串代码，不把原型属性或其他异常数据当作翻译键。
  if (typeof errorCode === 'string' && Object.hasOwn(errorKeys, errorCode)) return errorKeys[errorCode]
}
