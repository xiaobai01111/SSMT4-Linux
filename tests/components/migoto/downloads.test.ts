import { expect, test, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import type { DownloadJob, ProtonReply } from '@/desktop/bridge'
import type { MigotoMode } from '@/features/games/launch'
import { mountSurface } from '../support/mount'
import { action, at, hostImporter, core, desktopDownloads, desktopMigoto, expectFailure, failure, gimi, job, originalRelease, panel, projectBunny, restoreJobs, row, t, version, wwmi, wwmiDx12, zzmidx12 } from './fixtures'

function availableDownload(releases: ParentNode, version: string) {
  return vi.waitFor(() => {
    const button = action(row(releases, version), 'migoto.download.action')
    expect(button.disabled).toBe(false)
    return button
  })
}

test('发行行按来源去重，入队失败可重试，结算后重读两个本地清单', async () => {
  // 同时覆盖核心库已有任务与导入器重名版本，避免按纯版本号关联任务。
  const existing = job('18', core, 'v3.0.0'), otherSource = job('19', gimi.id, 'v2.0.0')
  const queued = job('20', core, 'v2.0.0')
  const { rows, downloads } = desktopDownloads([existing, otherSource])
  const pending = Promise.withResolvers<ProtonReply<DownloadJob>>()
  // 稳定宿主代码应映射为下载提示，同时保留诊断号并隐藏错误原文。
  downloads.enqueueLoaderRelease.mockResolvedValueOnce({ ...failure, errorCode: 'DOWNLOAD_TIMEOUT' }).mockReturnValueOnce(pending.promise)
  const migoto = desktopMigoto()
  const old = version('v1.0.0'), next = version('v2.0.0'), inQueue = version('v3.0.0')
  migoto.local.mockImplementation(async source => source === core ? [old] : [version('v7.0.0')])
  migoto.releases.mockImplementation(async source => source === core ? [old, next, inQueue] : [next])
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, mode: 'dx11', bridgeConfigured: true, bridgeModified: false },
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
  expect(downloads.enqueueLoaderRelease.mock.calls).toEqual([[core, next.version], [core, next.version]])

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
  downloads.enqueueLoaderRelease.mockImplementationOnce(async () => {
    migoto.local.mockImplementation(async source => source === core ? [installed] : [])
    return { value: complete }
  })
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, mode: 'dx11', bridgeConfigured: true, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  await vi.waitFor(() => expect(jobs.completed.migoto).toBe(1))
  const releases = panel(root, 'releases')
  const download = await availableDownload(releases, installed.version)
  const readsBefore = migoto.local.mock.calls.length
  // 现有任务在账本中已结算，不会再次触发完成计数；列表刷新必须来自本次下载回执。
  download.click()
  await vi.waitFor(() => expect(row(releases, installed.version).textContent).toContain(t('migoto.download.downloaded')))
  expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith(core, installed.version)
  expect(migoto.local.mock.calls.slice(readsBefore)).toEqual([[core]])
  expect(jobs.completed.migoto).toBe(1)
})

test('选择 ZZMIDX12 来源后只允许明确下载登记的版本', async () => {
  const importer = hostImporter({ ...gimi, id: 'zzmi', name: 'ZZMI', dx12: { ...projectBunny, package: 'projectbunny' as const, adapter: zzmidx12 } })
  const { rows, downloads } = desktopDownloads()
  const migoto = desktopMigoto()
  const pinned = version(zzmidx12.version)
  // 较新的发行版即使有可下载附件，也不是游戏登记的版本。
  const other = version('V0.2.0')
  const queued = job('29', zzmidx12.id, pinned.version)
  migoto.releases.mockImplementation(async source => source === zzmidx12.id ? [other, pinned] : [])
  downloads.enqueueLoaderRelease.mockImplementationOnce(async () => {
    rows.active = [queued]
    return { value: queued }
  })
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer, mode: 'zzmidx12', bridgeConfigured: true, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  const releases = panel(root, 'releases')
  at<HTMLInputElement>(root, `input[type="radio"][value="${zzmidx12.id}"]`).click()
  const download = await availableDownload(releases, pinned.version)
  expect(root.textContent).toContain(t('migoto.download.pinnedAdapter', { version: pinned.version }))
  const unpinned = row(releases, other.version)
  expect(unpinned.textContent).toContain(t('migoto.download.unavailable'))
  expect(unpinned.querySelector('button, a')).toBeNull()
  // 看版本和选择来源都不授权下载，只有这个按钮能提交所选附件。
  expect(downloads.enqueueLoaderRelease).not.toHaveBeenCalled()
  download.click()
  await vi.waitFor(() => expect(at(row(releases, pinned.version), 'a').getAttribute('href')).toBe('/downloads?job=29'))
  await vi.waitFor(() => expect(jobs.loading).toBe(false))
  // 结算后只有 ZZMIDX12 来源公布本地版本；刷新 XXMI 清单不能更新这一行。
  rows.active = []
  rows.history = [{ ...queued, phase: 'complete' }]
  migoto.local.mockImplementation(async source => source === zzmidx12.id ? [pinned] : [])
  await jobs.refresh()
  await vi.waitFor(() => expect(row(releases, pinned.version).textContent).toContain(t('migoto.download.downloaded')))
  // 部署需要同时看两个本地包，但不能预读 DX11 的版本。
  expect(migoto.local.mock.calls).toEqual([['projectbunny'], [zzmidx12.id], ['projectbunny'], [zzmidx12.id]])
  expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith(zzmidx12.id, pinned.version)
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
})

// 下载缓存不归某个游戏任务所有，即使游戏尚未安装也可以下载。
const managedImporter = hostImporter({ ...gimi, id: 'zzmi', gameId: 'zenless-zone-zero', taskId: undefined,
  dx12: { ...projectBunny, package: 'projectbunny' as const } })

const managedSources = [
  { runtime: 'projectbunny', mode: 'dx12' as const, importer: managedImporter, pinned: version(projectBunny.version, { sha256: projectBunny.sha256 }) },
  { runtime: wwmiDx12.package, mode: 'wwmi-dx12' as const, importer: hostImporter({ ...wwmi, wwmiDx12 }), pinned: originalRelease },
]

test.each(managedSources)('没有游戏或 Bridge 也可下载清单中的 $runtime，收据到达前不显示已下载', async ({ runtime, mode, importer, pinned }) => {
  const { rows, downloads } = desktopDownloads()
  const migoto = desktopMigoto()
  const queued = job('30', runtime, pinned.version), other = version('v9.0.0')
  // 即使列表意外含有更新标签，界面也只能提交当前清单固定的那一行。
  migoto.releases.mockImplementation(async source => source === runtime ? [pinned, other] : [])
  downloads.enqueueLoaderRelease.mockImplementationOnce(async () => { rows.active = [queued]; return { value: queued } })
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer, mode, bridgeConfigured: false, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  const releases = panel(root, 'releases')
  const download = await availableDownload(releases, pinned.version)
  expect(row(releases, other.version).querySelector('button, a')).toBeNull()
  expect(root.textContent).toContain(t('migoto.deployment.noGameInstall'))
  expect(downloads.enqueueLoaderRelease).not.toHaveBeenCalled()
  // 入队不是下载收据，也不等同于部署。
  download.click()
  await vi.waitFor(() => expect(at(row(releases, pinned.version), 'a').getAttribute('href')).toBe('/downloads?job=30'))
  expect(row(releases, pinned.version).textContent).not.toContain(t('migoto.download.downloaded'))
  // 只以本地已校验的缓存回执判断下载完成。
  await vi.waitFor(() => expect(jobs.loading).toBe(false))
  rows.active = []
  rows.history = [{ ...queued, phase: 'complete' }]
  migoto.local.mockImplementation(async source => source === runtime ? [pinned] : [])
  await jobs.refresh()
  await vi.waitFor(() => expect(row(releases, pinned.version).textContent).toContain(t('migoto.download.downloaded')))
  expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith(runtime, pinned.version)
  expect(migoto.deploy).not.toHaveBeenCalled()
  expect(migoto.save).not.toHaveBeenCalled()
  if (runtime === wwmiDx12.package) expect(row(panel(root, 'local'), pinned.version).textContent).toContain(t('migoto.download.downloaded'))
})

test.each(managedSources)('$runtime 同版本的收据摘要与清单不符时不显示已下载，也不提供覆盖', async ({ runtime, mode, importer, pinned }) => {
  const migoto = desktopMigoto(), local = { ...pinned, sha256: '1'.repeat(64) }
  // 长度与版本都相同，仅凭旧字段会把不同的发行包显示为已安装。
  migoto.local.mockImplementation(async source => source === runtime ? [local] : [])
  migoto.releases.mockImplementation(async source => source === runtime ? [pinned] : [])
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer, mode, bridgeConfigured: true, bridgeModified: false },
  })
  const releases = panel(root, 'releases')
  // 本地收据和发行行独立返回，冲突只能在两份证据都到达后判定。
  await vi.waitFor(() => expect(row(releases, local.version).textContent).toContain(t('migoto.download.componentConflict')))
  const releaseRow = row(releases, local.version)
  expect([...releaseRow.querySelectorAll('span')].map(badge => badge.textContent?.trim())).not.toContain(t('migoto.download.downloaded'))
  expect(releaseRow.querySelector('button, a')).toBeNull()
  expect(panel(root, 'local').textContent).toContain(local.version)
})

test.each([{ size: originalRelease.size - 1 }, { sha256: 'f'.repeat(64) }])('不接受原版 WWMI-DX12 标签下未登记的发行附件（%j）', async mismatch => {
  const migoto = desktopMigoto()
  // 保留清单标签，避免把附件校验失败误测成找不到登记版本。
  migoto.releases.mockImplementation(async source => source === wwmiDx12.package ? [{ ...originalRelease, ...mismatch }] : [])
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: hostImporter({ ...wwmi, wwmiDx12 }), mode: 'wwmi-dx12', bridgeConfigured: false, bridgeModified: false },
  })
  const release = await vi.waitFor(() => row(panel(root, 'releases'), wwmiDx12.version))
  expect(release.textContent).toContain(t('migoto.download.unavailable'))
  expect(release.querySelector('button, a')).toBeNull()
})

test.each([true, false])('切换模式不清除入队请求，迟到回执不重读隐藏的资源（结算已知：%s）', async alreadySettled => {
  const { runtime, importer, pinned } = managedSources[0]!
  const complete: DownloadJob = { ...job('33', runtime, pinned.version), phase: 'complete' }
  // 已记录的结算不会再次增加完成计数，未记录的结算则会通知所有列表。
  const { rows, downloads } = desktopDownloads([], alreadySettled ? [complete] : [])
  const pending = Promise.withResolvers<ProtonReply<DownloadJob>>()
  downloads.enqueueLoaderRelease.mockReturnValue(pending.promise)
  const migoto = desktopMigoto()
  migoto.releases.mockImplementation(async source => source === runtime ? [pinned] : [])
  const props = shallowReactive({
    bridge: migoto, importer, mode: 'dx12' as MigotoMode, bridgeConfigured: false, bridgeModified: false,
  })
  const { root, pinia } = await mountSurface(MigotoPackages, { props, globals: { ssmt4Desktop: { downloads } } })
  const jobs = restoreJobs(pinia)
  await vi.waitFor(() => {
    expect(jobs.loading).toBe(false)
    expect(jobs.completed.migoto).toBe(alreadySettled ? 1 : 0)
  })
  const download = await availableDownload(panel(root, 'releases'), pinned.version)
  download.click()

  // 当前游戏未登记该适配器；此模式无资源卡，但入队请求仍由下载仓库持有。
  props.mode = 'zzmidx12'
  await nextTick()
  expect(jobs.isSubmitted('migoto', complete.releaseId)).toBe(true)
  expect(root.querySelector('.migoto-packages')).toBeNull()
  migoto.local.mockClear()
  migoto.local.mockImplementation(async source => source === runtime ? [pinned] : [])
  rows.history = [complete]
  // 宿主可能在离开资源页后才返回发布收据，后台任务仍必须正常结算。
  pending.resolve({ value: complete })
  await vi.waitFor(() => expect(jobs.isSubmitted('migoto', complete.releaseId)).toBe(false))
  expect(jobs.completed.migoto).toBe(1)
  expect(migoto.local).not.toHaveBeenCalled()
  expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith(runtime, pinned.version)

  // 返回有资源的模式才重读磁盘；下载状态来自新读取的收据，而非旧界面。
  props.mode = 'dx12'
  await vi.waitFor(() => expect(row(panel(root, 'releases'), pinned.version).textContent).toContain(t('migoto.download.downloaded')))
  expect(migoto.local).toHaveBeenCalledExactlyOnceWith(runtime)
})
