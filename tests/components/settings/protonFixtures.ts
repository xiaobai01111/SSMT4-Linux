import { expect, vi } from 'vitest'
import { h, onBeforeUnmount, onMounted } from 'vue'
import ProtonSettings from '@/components/settings/proton/ProtonSettings.vue'
import type { DownloadJob, LocalProton, ProtonFamily, ProtonRelease, VersionKind } from '@/desktop/bridge'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import { mountSurface } from '../support/mount'

type Desktop = NonNullable<Window['ssmt4Desktop']>
// 发行目录顺序由来源决定；故意保持与界面排序相反的顺序。
export const older: ProtonRelease = { id: 'ge.1.10', version: 'GE-Proton 1', source: 'GitHub',
  familyId: 'ge', published: '2025-12-31T10:00:00Z', arch: 'x86_64', size: 1024 }
// 使用带时区的发布时间，避免测试依赖运行机器的本地日期。
export const latest: ProtonRelease = { ...older, id: 'ge.2.20', version: 'GE-Proton 2', prerelease: true,
  published: '2026-01-01T22:00:00-05:00', size: 2 * 1024 ** 2 }
export const ge: ProtonFamily = { id: 'ge', name: 'GE-Proton', versions: [older, latest], installable: true, error: null,
  releaseActions: { [older.id]: 'install', [latest.id]: 'install' } }

// 已安装的身份来自受管附件回执，不用显示名或绝对目录推算。
export function installed(release = older): LocalProton {
  return { id: release.id, version: release.version, path: '/library/' + release.id, source: release.source,
    family: ge.name, familyId: ge.id, arch: release.arch, packageType: 'binary', managed: true, canRemove: true }
}

export function library(...versions: LocalProton[]) {
  // 模拟本次扫描的独立回执，不让同名外部工具占用远程附件。
  const releaseActions = Object.fromEntries(versions.filter(item => item.managed).map(item => [item.id, 'installed' as const]))
  return { directory: '/library', warnings: [], versions, releaseActions }
}

// 回执与请求拒绝的 null 不同：无结果的成功修改仍有 value。
export function protonBridge() {
  return {
    remote: vi.fn<Desktop['versions']['remote']>().mockResolvedValue({ value: [ge] }),
    local: vi.fn<Desktop['versions']['local']>().mockResolvedValue({ value: library(installed()) }),
    remove: vi.fn<Desktop['versions']['remove']>().mockResolvedValue({ value: null }),
    importInstalled: vi.fn<Desktop['versions']['importInstalled']>().mockResolvedValue({ value: null }),
    forget: vi.fn<Desktop['versions']['forget']>().mockResolvedValue({ value: null }),
  }
}

export function downloadBridge(active: DownloadJob[] = []) {
  // 下载完成应从活动列表移入历史；失踪任务另走 get，不能凭本地文件猜测成功。
  const rows = { active, history: [] as DownloadJob[] }
  const list = vi.fn(async (scope: keyof typeof rows) => ({ value: { items: rows[scope], nextCursor: null, historyRevision: '1' } }))
  return { rows, downloads: { list, enqueue: vi.fn<Desktop['downloads']['enqueue']>() } }
}

export async function mountVersions(desktop?: Record<string, unknown>, kind: VersionKind = 'proton') {
  const surface = await mountSurface({ setup() {
    const jobs = useVersionJobsStore()
    // 沿用主窗口的队列生命周期，测试不直接向 Pinia 注入任务或完成状态。
    onMounted(jobs.restore)
    onBeforeUnmount(jobs.stop)
    return () => h(ProtonSettings, { kind })
  } }, { globals: { ssmt4Desktop: desktop } })
  return { ...surface, jobs: useVersionJobsStore(surface.pinia) }
}

// 概览按标签找统计项，测试不依赖本地化后卡片的位置。
export function summary(root: ParentNode, label: string) {
  // 概览是描述列表：标签在 dt，数值在同一格的 dd。
  return [...root.querySelectorAll('.overview-stat')].find(el => el.querySelector('dt')?.textContent === label)
    ?.querySelector('dd')?.textContent
}

// 以发行版名称查找面板；列表顺序会随扫描回执变化，不能拿数组下标当身份。
export function family(root: ParentNode, name: string) {
  const section = [...root.querySelectorAll('details')].find(el => el.querySelector('summary strong')?.textContent === name)
  expect(section, name).toBeDefined()
  return section!
}
