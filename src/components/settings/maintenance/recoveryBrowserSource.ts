import type { MetadataItem } from '@/desktop/bridge'

// 同一来源的待查和读失败项都可复查，只有前者按等待状态展示。
export function isBrowserSourceWaiting(item: MetadataItem) {
  return item.state === 'runtime-pending' && !!item.browserSource
}
