import type { ProgramVersions } from './bridge'

const releasePriority = { update: 4, current: 4, local_newer: 4, unknown: 4, prerelease_only: 3, unavailable: 2, error: 1, preview_unsupported: 0 }
const updatesFirst = { ...releasePriority, update: 5 }

function rank(release: ProgramVersions['sources'][number]['release'], ranks: typeof releasePriority) {
  // 未检测的来源不占位置；有检测回执但没有状态码的来源是错误，不是空结果。
  return release ? ranks[release.status ?? 'error'] : -1
}

// 正式版比较优先于预发布和空列表；同等级保留首个来源及其宿主索引。
export function selectVersionRelease(sources: ProgramVersions['sources'], preferUpdate = false) {
  let index = -1
  let priority = -1
  const ranks = preferUpdate ? updatesFirst : releasePriority
  for (let candidate = 0; candidate < sources.length; candidate++) {
    const next = rank(sources[candidate]?.release, ranks)
    if (next <= priority) continue
    index = candidate
    priority = next
    if (next === ranks.update) break
  }
  return { index, release: sources[index]?.release }
}
