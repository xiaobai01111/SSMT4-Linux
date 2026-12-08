import type { ProgramVersions } from './bridge'

const releasePriority = { update: 4, current: 4, local_newer: 4, unknown: 4, prerelease_only: 3, unavailable: 2, error: 1 }

// 正式版比较优先于预发布和空列表；同等级保留首个来源及其宿主索引。
export function selectVersionRelease(sources: ProgramVersions['sources']) {
  let index = -1
  let priority = 0
  for (let candidate = 0; candidate < sources.length; candidate++) {
    const release = sources[candidate]?.release
    // 读取配置时没有检测结果，不能把它当成确认无发布。
    if (!release) continue
    const next = releasePriority[release.status ?? 'error']
    if (next <= priority) continue
    index = candidate
    priority = next
    if (priority === releasePriority.update) break
  }
  return { index, release: sources[index]?.release }
}
