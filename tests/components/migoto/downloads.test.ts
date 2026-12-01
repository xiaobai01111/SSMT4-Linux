import { ElNotification } from 'element-plus'
import type { Pinia } from 'pinia'
import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import type { DownloadJob, ProtonReply } from '@/desktop/bridge'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import { mountSurface } from '../support/mount'
import { action, at, core, desktopMigoto, expectFailure, failure, gimi, panel, row, t, version } from './fixtures'

function job(jobId: string, source: string, tag: string): DownloadJob {
  return { jobId, kind: 'migoto', releaseId: `${source}:${tag}`, name: tag, phase: 'queued',
    received: 0, total: null, bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null }
}

// 活动队列和结算记录是不同宿主分页；完成时要把任务从前者移到后者。
function desktopDownloads(active: DownloadJob[] = [], history: DownloadJob[] = []) {
  const rows = { active, history }
  const downloads = {
    list: vi.fn(async (scope: 'active' | 'history') => ({ value: { items: rows[scope], nextCursor: null, historyRevision: '1' } })),
    enqueueMigoto: vi.fn<(source: string, tag: string) => Promise<ProtonReply<DownloadJob>>>(),
  }
  return { rows, downloads }
}

function restoreJobs(pinia: Pinia) {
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

test('发行行按来源去重，入队失败可重试，结算后重读两个本地清单', async () => {
  // 同时覆盖核心库已有任务与导入器重名版本，避免按纯版本号关联任务。
  const existing = job('18', core, 'v3.0.0'), otherSource = job('19', gimi.id, 'v2.0.0')
  const queued = job('20', core, 'v2.0.0')
  const { rows, downloads } = desktopDownloads([existing, otherSource])
  const pending = Promise.withResolvers<ProtonReply<DownloadJob>>()
  // 稳定宿主代码应映射为下载提示，同时保留诊断号并隐藏错误原文。
  downloads.enqueueMigoto.mockResolvedValueOnce({ ...failure, errorCode: 'DOWNLOAD_TIMEOUT' }).mockReturnValueOnce(pending.promise)
  const migoto = desktopMigoto()
  const old = version('v1.0.0'), next = version('v2.0.0'), inQueue = version('v3.0.0')
  migoto.local.mockImplementation(async source => source === core ? [old] : [version('v7.0.0')])
  migoto.releases.mockImplementation(async source => source === core ? [old, next, inQueue] : [next])
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, bridgeConfigured: true, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  const releases = panel(root, 'releases')
  // 已在队列中的版本应该导航到后台任务，而不是提供第二个下载入口。
  await vi.waitFor(() => expect(at(row(releases, inQueue.version), 'a').getAttribute('href')).toBe('/downloads?job=18'))
  const download = action(row(releases, next.version), 'migoto.download.action')
  expect(download.disabled).toBe(false)
  expect(row(releases, old.version).textContent).toContain(t('migoto.download.downloaded'))

  // 失败不会生成活动任务，保留下载按钮供用户主动重试。
  download.click()
  await vi.waitFor(() => expectFailure(document.body, 'download.failure.timeout'))
  expect(download.disabled).toBe(false)
  expect(row(releases, next.version).querySelector('a')).toBeNull()
  // 重试请求未收到任务号时，也要阻止同一行重复入队。
  download.click()
  await nextTick()
  expect(download.disabled).toBe(true)
  download.click()
  expect(downloads.enqueueMigoto.mock.calls).toEqual([[core, next.version], [core, next.version]])

  // 真实任务号由入队回执分配；在状态读取与进度链接两处保持同一标识。
  rows.active.push(queued)
  pending.resolve({ value: queued })
  await vi.waitFor(() => expect(at(row(releases, next.version), 'a').getAttribute('href')).toBe('/downloads?job=20'))
  await vi.waitFor(() => expect(jobs.loading).toBe(false))

  // 下载完成不等于预先写入本地列表；只有读取宿主已发布的资源后才显示“已下载”。
  rows.active = [existing, otherSource]
  rows.history = [{ ...queued, phase: 'complete' }]
  migoto.local.mockImplementation(async source => source === core ? [old, next] : [version('v7.0.0')])
  await jobs.refresh()
  await vi.waitFor(() => expect(row(releases, next.version).textContent).toContain(t('migoto.download.downloaded')))
  expect(row(releases, next.version).querySelector('a, button')).toBeNull()
  expect(row(panel(root, 'local'), next.version).textContent).toContain('2 KiB')
  expect(migoto.local.mock.calls).toEqual([[core], [gimi.id], [core], [gimi.id]])
  // 核心库完成后，另一来源同名版本仍指向它自己的任务号。
  at<HTMLInputElement>(root, `input[type="radio"][value="${gimi.id}"]`).click()
  await vi.waitFor(() => expect(at(row(releases, next.version), 'a').getAttribute('href')).toBe('/downloads?job=19'))
})

test('入队返回已结算任务时也重新读取该来源的本地清单', async () => {
  // 历史已结算但最初本地包不可见，模拟宿主返回旧任务号而未重新启动下载。
  const installed = version('v1.4.0')
  const complete: DownloadJob = { ...job('23', core, installed.version), phase: 'complete' }
  const { downloads } = desktopDownloads([], [complete])
  const migoto = desktopMigoto()
  migoto.releases.mockResolvedValue([installed])
  downloads.enqueueMigoto.mockImplementationOnce(async () => {
    migoto.local.mockImplementation(async source => source === core ? [installed] : [])
    return { value: complete }
  })
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, bridgeConfigured: true, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  await vi.waitFor(() => expect(jobs.completed.migoto).toBe(1))
  const releases = panel(root, 'releases')
  const download = await vi.waitFor(() => {
    const button = action(row(releases, installed.version), 'migoto.download.action')
    expect(button.disabled).toBe(false)
    return button
  })
  const readsBefore = migoto.local.mock.calls.length
  // 现有任务在账本中已结算，不会再次触发完成计数；列表刷新必须来自本次下载回执。
  download.click()
  await vi.waitFor(() => expect(row(releases, installed.version).textContent).toContain(t('migoto.download.downloaded')))
  expect(downloads.enqueueMigoto).toHaveBeenCalledExactlyOnceWith(core, installed.version)
  expect(migoto.local.mock.calls.slice(readsBefore)).toEqual([[core]])
  expect(jobs.completed.migoto).toBe(1)
})
