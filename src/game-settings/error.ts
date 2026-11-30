// 即时 IPC 拒绝和已保存的维护结果共用代码；其他故障仍展示原始原因。
export function gameErrorKey(cause: unknown) {
  const reply: unknown = cause instanceof Error ? cause.cause : cause
  if (!reply || typeof reply !== 'object' || !('errorCode' in reply)) return
  switch (reply.errorCode) {
    case 'GAME_OR_PREFIX_BUSY': return 'game.common.gameOrPrefixBusy'
    case 'GAME_RULES_MOD_UNSUPPORTED': return 'game.rules.middlewareUnsupported'
  }
}
