import { ElNotification } from 'element-plus'
import type { Pinia } from 'pinia'
import { expect, onTestFinished, vi } from 'vitest'
import { nextTick } from 'vue'
import type { DownloadJob, ProtonReply } from '@/desktop/bridge'
import type { MigotoBridge, MigotoOptions, MigotoSnapshot, MigotoVersion } from '@/features/mods/migoto'
import { uiText } from '@/shared/ui-text'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

export const core = 'xxmi-libs'
// 模拟宿主的十进制任务标识，以暴露任何转换为 JS number 时的截断。
export const taskId = '9007199254740993'
export const options: MigotoOptions = {
  executable: '/fixtures/ssmt4-bridge.exe', packageDirectory: '', libraryDirectory: '', arguments: '',
  method: 'direct', priority: 'normal', delay: 0, timeout: 2, injection: 'hook',
  forceRendering: false, silentWarnings: false, hunting: false, exportShaders: false, callLogging: false, debugLogging: false,
}

// 第二个导入器已登记来源但尚未安装游戏，避免把资源包可用性和部署资格混为一谈。
export const gimi = {
  id: 'gimi', name: 'GIMI', repo: 'SilentNightSound/GIMI-Package', gameId: 'genshin-impact', gameName: '原神',
  options, taskId,
}
export const srmi = {
  id: 'srmi', name: 'SRMI', repo: 'SpectrumQT/SRMI-Package', gameId: 'honkai-star-rail', options,
}
export const snapshot: MigotoSnapshot = { enabled: true, dataDir: '/launcher/data/', importers: [gimi, srmi] }
export const projectBunny = { importer: 'projectbunny', argument: '-use-d3d12', version: 'v1.3.28', sha256: 'a'.repeat(64) }
export const zzmidx12 = { id: 'zzmidx12', version: 'V0.1.0', sha256: 'c7d1c9eb82fc6b547e3950e16e98033f22edb7112cac3555fca17605d0024c06' } as const
export const wwmi = {
  id: 'wwmi', name: 'WWMI', repo: 'SpectrumQT/WWMI-Package', gameId: 'wuthering-waves', options,
  dx12Status: { importer: 'wwmi-dx12-rt', version: 'v1.0.8' } as const,
}
export const wwmiDx12 = {
  package: 'wwmi-dx12', version: 'v2026.11.2', size: 22909969,
  sha256: 'd89e731ea32ed0af6fdce6cee276294b3ca06aaba3d763fda99f4179fdf82eef',
  runtimeSha256: '54be2dacca76cc31813c313d3cf2456db746505c01d7b24cd9bb7467ae04215d',
} as const

// 使用可复现的宿主诊断号，检查私有错误原文没有泄露到界面。
export const failure = { error: 'private host path /srv/migoto/registry', operationId: 'a-1-2' }
export const t = (key: string, params?: Record<string, string | number>) => uiText('zh-CN', key, params)

// 以跨午夜的上游时间测试 UTC 日期，避免用本机时区得到另一日。
export function version(version: string, traits: Partial<Omit<MigotoVersion, 'version'>> = {}): MigotoVersion {
  return { version, size: 2048, publishedAt: '2026-02-01T23:30:00-02:00', ...traits }
}

export const originalRelease = version(wwmiDx12.version, { size: wwmiDx12.size, sha256: wwmiDx12.sha256, publishedAt: '2026-11-20T21:55:52Z' })

// 写操作没有通用成功回执；用例必须声明宿主实际保存或拒绝的状态。
export function desktopMigoto(initial = snapshot) {
  return {
    read: vi.fn<MigotoBridge['read']>().mockResolvedValue(initial),
    local: vi.fn<MigotoBridge['local']>().mockResolvedValue([]),
    releases: vi.fn<MigotoBridge['releases']>().mockResolvedValue([]),
    save: vi.fn<MigotoBridge['save']>(), deploy: vi.fn<MigotoBridge['deploy']>(), undeploy: vi.fn<MigotoBridge['undeploy']>(),
    mods: vi.fn<MigotoBridge['mods']>().mockResolvedValue([]),
  }
}

export function at<T extends Element>(root: ParentNode, selector: string) {
  const el = root.querySelector<T>(selector)
  if (!el) throw new Error(`Missing element: ${selector}`)
  return el
}

// 由 aria-labelledby 关联本地和远程面板，不依赖两张表的排列位置。
export function panel(root: ParentNode, kind: 'local' | 'releases') {
  return at(root, `.package-panel[aria-labelledby$="-${kind}"]`)
}

// 本地和远程表可同时有相同版本，先限定表格，再通过行标题匹配。
export function row(tablePanel: ParentNode, version: string) {
  const entry = [...tablePanel.querySelectorAll('tbody tr')].find(el => el.querySelector('th[scope="row"]')?.textContent === version)
  if (!entry) throw new Error(`Missing package version: ${version}`)
  return entry
}

// 按可见译文定位控件，也支持只有 aria-label 的增减按钮。
function named<K extends 'button' | 'label'>(root: ParentNode, tag: K, name: string) {
  const element = [...root.querySelectorAll(tag)].find(el => (el.getAttribute('aria-label') ?? el.textContent?.trim()) === name)
  if (!element) throw new Error(`Missing ${tag}: ${name}`)
  return element
}

export function action(root: ParentNode, key: string) {
  return named(root, 'button', t(key))
}

// 使用标签实际关联的控件，避免依赖挂载时生成的元素 ID。
export function field<T extends HTMLInputElement | HTMLSelectElement>(root: ParentNode, key: string, params?: Record<string, string>) {
  const name = t(key, params)
  const control = named(root, 'label', name).control
  if (!control) throw new Error(`Missing control for label: ${name}`)
  return control as T
}

export async function setValue(control: HTMLInputElement | HTMLSelectElement, value: string, event = 'input') {
  // 直接赋值不触发 v-model；事件与交互一致才能检验草稿或来源切换。
  control.value = value
  control.dispatchEvent(new Event(event, { bubbles: true }))
  await nextTick()
}

export function expectFailure(alert: Element, key: string) {
  expect(alert.textContent).toContain(`${t(key)} [诊断 ${failure.operationId}]`)
  expect(alert.textContent).not.toContain(failure.error)
}

export function job(jobId: string, source: string, tag: string): DownloadJob {
  return { jobId, kind: 'migoto', releaseId: `${source}:${tag}`, name: tag, phase: 'queued',
    received: 0, total: null, bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null }
}

// 活动队列和结算记录是不同宿主分页；完成时要把任务从前者移到后者。
export function desktopDownloads(active: DownloadJob[] = [], history: DownloadJob[] = []) {
  const rows = { active, history }
  const downloads = {
    list: vi.fn(async (scope: 'active' | 'history') => ({ value: { items: rows[scope], nextCursor: null, historyRevision: '1' } })),
    enqueueMigoto: vi.fn<(source: string, tag: string) => Promise<ProtonReply<DownloadJob>>>(),
  }
  return { rows, downloads }
}

export function restoreJobs(pinia: Pinia) {
  // 根应用负责订阅下载队列；独立挂载仍使用同一真实仓库和轮询生命周期。
  const jobs = useVersionJobsStore(pinia)
  jobs.restore()
  onTestFinished(async () => {
    jobs.stop()
    ElNotification.closeAll()
    await vi.waitFor(() => expect(document.querySelector('.el-notification')).toBeNull())
  })
  return jobs
}
