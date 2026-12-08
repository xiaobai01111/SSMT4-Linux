import type { MetadataItem } from '@/desktop/bridge'

const unobserved = 'dataRecovery.reason.browserSourceUnobserved'
const recheck = 'dataRecovery.reason.browserSourceRecheck'
const legacyReason = '无法在已登记的 Chromium 档案与来源中核对数据'
// 只翻译宿主明确标记的档案失败；不把任意原因解释为可重试的来源。
const failureReasons: Record<string, string> = {
  'Chromium 用户数据格式无法完整校验，原件未修改': 'dataRecovery.reason.browserSourceUnreadable',
  '书签包含带凭据的地址；需重新配置，原件未修改': 'dataRecovery.reason.browserSourceBookmarkCredentials',
}

// 草稿键含来源摘要与受限用途，不接受任意后缀进入普通窗口的核对入口。
function validSourceKey({ kind, key }: MetadataItem) {
  if (kind === 'browser-draft') return /^[a-f0-9]{64}:(?:preview|game:[a-z0-9_-]{1,96})$/.test(key)
  return (kind === 'browser-bookmarks' || kind === 'browser-mod-preferences') && /^[a-f0-9]{64}$/.test(key)
}

// 普通窗口只读已经登记且尚无决策的可信来源，不能复用计划回执。
export function browserSourceCheckReason(item: MetadataItem) {
  if (!item.reason || item.source !== 'trusted' || item.generation < 1
    || item.actions.length || item.receiptState || item.receiptGroup || !validSourceKey(item)) return
  if (item.state === 'runtime-pending') {
    if (item.reason === unobserved || item.reason === recheck) return item.reason
    // 旧报告把未观测与暂时读不到合用一个原因；只允许重新读取，不推断任何结果。
    if (item.reason === legacyReason) return 'dataRecovery.reason.browserSourceNeedsRecheck'
  }
  if (item.state === 'unavailable' && Object.hasOwn(failureReasons, item.reason)) return failureReasons[item.reason]
}

// 列表按来源合并不同角色及草稿，但每条记录仍保留原键供计划使用。
export function browserSourceDigest(item: MetadataItem) {
  if (browserSourceCheckReason(item)) return item.key.slice(0, 64)
}

export function isBrowserSourceWaiting(item: MetadataItem) {
  return item.state === 'runtime-pending' && !!browserSourceCheckReason(item)
}
