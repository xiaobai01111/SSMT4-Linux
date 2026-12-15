import { expect, test, vi } from 'vitest'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { DownloadJob } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { installed, installStatus } from '../games/fixtures'
import { action, at, hostImporter, reshadeId, core, desktopDownloads, desktopMigoto, expectFailure, failure, field, job, originalRelease, panel, restoreJobs, row, setValue, snapshot, t, taskId, version, wwmi, wwmiDx12 } from './fixtures'

// 固定两个不同摘要：发行清单记录安装器，宿主另行校验从中提取的 DLL。
const reshade = { version: '6.8.0', size: 4_318_424, sha256: 'e'.repeat(64), runtimeSha256: 'f'.repeat(64) }
const reshadeRelease = version(reshade.version, reshade)
const managedWwmi = hostImporter({ ...wwmi, wwmiDx12: { ...wwmiDx12, reshade } })

// 只读部署区内当前资源的状态，避免误匹配上方下载表或其他资源的反馈。
function resourceStatus(root: ParentNode, label: string) {
  const item = [...root.querySelectorAll('.deploy-panel .deploy-field')].find(el => el.querySelector('.field-caption')?.textContent?.includes(label))
  return item?.querySelector('[role="status"]')?.textContent
}
const reshadeLabel = t('migoto.download.reshadeAddon')
const originalLabel = t('migoto.download.wwmiDx12Original')
const coreLabel = t('migoto.download.package', { importer: wwmi.name })

test.each([true, false])('原版部署逐项显示清单冲突、缺件或手动来源（受管：%s）', async managed => {
  const migoto = desktopMigoto()
  // 已下载但摘要不符的包与根本不存在的包是两种不同的部署阻碍。
  migoto.local.mockImplementation(async source => source === wwmiDx12.package ? [{ ...originalRelease, sha256: '0'.repeat(64) }] : [])
  const { root } = await mountSurface(MigotoPackages, { props: { bridge: migoto, mode: 'wwmi-dx12',
    importer: hostImporter({ ...managedWwmi, taskId, wwmiDx12: managed ? managedWwmi.wwmiDx12 : wwmiDx12 }), bridgeConfigured: true, bridgeModified: false } })
  await vi.waitFor(() => expect(resourceStatus(root, originalLabel)).toBe(t('migoto.download.componentConflict')))
  expect(resourceStatus(root, reshadeLabel)).toBe(t(managed ? 'migoto.deployment.notDownloaded' : 'migoto.deployment.manualReShade'))
  expect(resourceStatus(root, coreLabel)).toBe(t('migoto.deployment.notDownloaded'))
  expect(action(root, 'migoto.deployment.deploy').disabled).toBe(true)
})

test.each([false, true])('WWMI-DX12 下载 ReShade 但不部署（已有原版：%s）', async originalInstalled => {
  const { rows, downloads } = desktopDownloads()
  const migoto = desktopMigoto()
  migoto.local.mockImplementation(async source => originalInstalled && source === wwmiDx12.package ? [originalRelease] : [])
  migoto.releases.mockImplementation(async source => source === wwmiDx12.package ? [originalRelease] : [reshadeRelease])
  downloads.enqueueLoaderRelease.mockImplementation(async (source, tag) => {
    const queued = job(source === reshadeId ? '32' : '31', source, tag)
    rows.active.push(queued)
    return { value: queued }
  })
  // 没有游戏或 Bridge 设置也可以下载；浏览列表本身不能提交任务。
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: managedWwmi, mode: 'wwmi-dx12', bridgeConfigured: false, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  restoreJobs(pinia)
  const releases = panel(root, 'releases')
  expect(downloads.enqueueLoaderRelease).not.toHaveBeenCalled()
  // 只有原版已有本地收据时，才走单独补装 ReShade 的路径。
  if (originalInstalled) {
    await vi.waitFor(() => expect(row(releases, wwmiDx12.version).textContent).toContain(t('migoto.download.supplementReShadeHint')))
    at<HTMLInputElement>(root, `input[value="${reshadeId}"]`).click()
  }
  // 在操作行、而非另一个分区确认此次提交的范围。
  const tag = originalInstalled ? reshade.version : wwmiDx12.version
  const download = await vi.waitFor(() => action(row(releases, tag), 'migoto.download.action'))
  download.click()
  // 切换来源发生在第二项回执前；后台仍应提交原来选择的附件。
  if (!originalInstalled) at<HTMLInputElement>(root, `input[value="${reshadeId}"]`).click()
  await vi.waitFor(() => expect(at(row(releases, reshade.version), 'a').getAttribute('href')).toBe('/downloads?job=32'))
  const expected = originalInstalled ? [] : [[wwmiDx12.package, wwmiDx12.version]]
  expect(downloads.enqueueLoaderRelease.mock.calls).toEqual([...expected, [reshadeId, reshade.version]])
  expect(migoto.deploy).not.toHaveBeenCalled()
})

test.each([true, false])('双提交刷新已结算的第二项，只采信本地收据（DLL 有效：%s）', async valid => {
  const complete: DownloadJob = { ...job('34', reshadeId, reshade.version), phase: 'complete' }
  const { rows, downloads } = desktopDownloads([], [complete])
  const migoto = desktopMigoto()
  migoto.releases.mockImplementation(async source => source === reshadeId ? [reshadeRelease] : [originalRelease])
  downloads.enqueueLoaderRelease.mockImplementation(async (source, tag) => {
    if (source === reshadeId) {
      // 历史完成记录不会因 DLL 内容破坏而消失，只有本地 IPC 能识别损坏。
      migoto.local.mockImplementation(async key => key === reshadeId ? (valid ? [reshadeRelease] : failure) : [])
      return { value: complete }
    }
    const queued = job('35', source, tag)
    rows.active = [queued]
    return { value: queued }
  })
  const { root, pinia } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: managedWwmi, mode: 'wwmi-dx12', bridgeConfigured: false, bridgeModified: false },
    globals: { ssmt4Desktop: { downloads } },
  })
  const jobs = restoreJobs(pinia)
  // 先等历史恢复，确保入队回执复用的是已经计数的任务，不能靠完成计数刷新。
  await vi.waitFor(() => expect(jobs.completed.migoto).toBe(1))
  const releases = panel(root, 'releases')
  migoto.local.mockClear()
  action(row(releases, originalRelease.version), 'migoto.download.action').click()
  // 第二项还没选中时就要重查本地；之后切换来源不是这次读取的原因。
  await vi.waitFor(() => expect(migoto.local).toHaveBeenCalledWith(reshadeId))
  expect(jobs.completed.migoto).toBe(1)
  at<HTMLInputElement>(root, `input[value="${reshadeId}"]`).click()
  if (valid) await vi.waitFor(() => expect(row(releases, reshade.version).textContent).toContain(t('migoto.download.downloaded')))
  else {
    // 本地校验错误保留诊断号，历史完成记录不能替代缓存收据。
    const alert = await vi.waitFor(() => at(panel(root, 'local'), '[role="alert"]'))
    expectFailure(alert, 'migoto.download.localFailed')
    expect(row(releases, reshade.version).textContent).not.toContain(t('migoto.download.downloaded'))
  }
})

test('ReShade 校验失败后可查看并重试，发布后需要手动复检', async () => {
  // 载入档案中已保存的原版模式，通过真实设置页切换到资源分区。
  const importer = { ...managedWwmi, gameName: '鸣潮' }
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  const queued = job('37', reshadeId, reshade.version)
  const failed: DownloadJob = { ...queued, jobId: '36', phase: 'failed', error: 'ReShade64.dll SHA-256 mismatch' }
  const { rows, downloads } = desktopDownloads([], [failed])
  const loaderCheck = vi.fn().mockResolvedValueOnce({ value: { ready: false, checks: [{ id: 'reshade', status: 'missing' }] } })
    .mockResolvedValueOnce({ value: { ready: true, checks: [] } })
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12' } } })
  migoto.releases.mockImplementation(async source => source === reshadeId ? [reshadeRelease] : [originalRelease])
  migoto.local.mockImplementation(async source => source === wwmiDx12.package ? [originalRelease] : [])
  downloads.enqueueLoaderRelease.mockImplementationOnce(async () => { rows.active = [queued]; return { value: queued } })
  const { root, pinia } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read, loaderCheck } } },
  })
  const jobs = restoreJobs(pinia)
  const recheck = await vi.waitFor(() => action(root, 'migoto.check.recheck'))
  recheck.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.check.notReady')))
  at<HTMLInputElement>(root, `input[value="${reshadeId}"]`).click()
  const release = () => row(panel(root, 'releases'), reshade.version)
  const retry = await vi.waitFor(() => action(release(), 'settings.retry'))
  // 失败信息来自宿主历史，不从本地目录为空推断；保留实际任务号。
  expect(release().textContent).toContain(failed.error)
  expect(resourceStatus(root, reshadeLabel)).toBe(t('download.progress.failed'))
  expect(resourceStatus(root, originalLabel)).toBe(t('migoto.download.downloaded'))
  expect(at(release(), 'a').getAttribute('href')).toBe('/downloads?job=36')

  retry.click()
  // 重试交给同一队列的新任务，不能继续显示旧失败或链接旧任务。
  await vi.waitFor(() => expect(release().textContent).toContain(t('download.progress.queued')))
  expect(at(release(), 'a').getAttribute('href')).toBe('/downloads?job=37')
  expect(resourceStatus(root, reshadeLabel)).toBe(t('download.progress.queued'))
  expect(release().textContent).not.toContain(failed.error)
  await vi.waitFor(() => expect(jobs.loading).toBe(false))
  // 同类别、同标签但来源不同的发布，不能把这份报告清掉。
  rows.history = [{ ...job('38', core, reshade.version), phase: 'complete' }, failed]
  await jobs.refresh()
  expect(root.textContent).toContain(t('migoto.check.notReady'))
  expect(root.textContent).not.toContain(t('migoto.check.componentPublished'))

  // 结算和本地收据分别由宿主返回；两者都不能替代运行时依赖检查。
  rows.active = []
  rows.history.unshift({ ...queued, phase: 'complete' })
  migoto.local.mockImplementation(async source => source === reshadeId ? [reshadeRelease] : [originalRelease])
  await jobs.refresh()
  await vi.waitFor(() => expect(release().textContent).toContain(t('migoto.download.downloaded')))
  expect(resourceStatus(root, reshadeLabel)).toBe(t('migoto.download.downloaded'))
  expect(root.textContent).toContain(t('migoto.check.componentPublished'))
  expect(at(root, '.more-options').textContent).toContain(t('migoto.panel.recheck'))
  expect(root.textContent).not.toContain(t('migoto.check.notReady'))
  expect(root.textContent).not.toContain(t('migoto.check.ready'))
  expect(loaderCheck).toHaveBeenCalledOnce()
  expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith(reshadeId, reshade.version)

  // 只有用户主动复检后，才允许显示新的就绪结论。
  recheck.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.check.ready')))
  expect(root.textContent).not.toContain(t('migoto.check.componentPublished'))
})

test('已下载的原版只在明确部署后启用取消，取消后保留缓存和 DX11 部署', async () => {
  const dx11 = { library: 'v1', importer: 'v2' }
  const importer = { ...managedWwmi, gameName: '鸣潮', taskId, deployment: dx11 }
  const initial = { ...snapshot, importers: [importer] }
  const migoto = desktopMigoto(initial)
  const corePackage = version('v7.2.1')
  migoto.local.mockImplementation(async source => {
    if (source === wwmiDx12.package) return [originalRelease]
    if (source === reshadeId) return [reshadeRelease]
    return source === wwmi.id ? [corePackage] : []
  })
  // 发行服务离线时也可以选用缓存，下载按钮和部署回执不得彼此替代。
  migoto.releases.mockResolvedValue(failure)
  migoto.deploy.mockResolvedValue({ ...initial, importers: [{ ...importer, dx12Deployments: ['wwmi-dx12'] }] })
  migoto.undeploy.mockResolvedValue(initial)
  const { downloads } = desktopDownloads()
  const status = installStatus({ gameId: wwmi.gameId, installed: { ...installed, jobId: taskId } })
  const gameStatus = vi.fn().mockResolvedValue({ value: status })
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12' } } })
  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads: { ...downloads, gameStatus }, gameProfiles: { read } } },
  })
  const panelEl = await vi.waitFor(() => at(root, '.deploy-panel'))
  const pick = await vi.waitFor(() => field<HTMLSelectElement>(panelEl, 'migoto.download.package', { importer: wwmi.name }))
  const deploy = () => action(panelEl, 'migoto.deployment.deploy')
  expect(panelEl.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId }))
  expect(deploy().disabled).toBe(true)
  expect(migoto.deploy).not.toHaveBeenCalled()
  await vi.waitFor(() => expect(pick.disabled).toBe(false))
  expect(resourceStatus(root, coreLabel)).toBe(t('migoto.deployment.awaitingSelection'))
  await setValue(pick, corePackage.version, 'change')
  await vi.waitFor(() => expect(deploy().disabled).toBe(false))
  expect(resourceStatus(root, coreLabel)).toBe(t('migoto.deployment.sourceSelected'))
  // 选中候选版本仅获得提交资格；已部署状态仍来自任务回执。
  deploy().click()
  const cancel = await vi.waitFor(() => action(panelEl, 'migoto.deployment.undeploy'))
  expect(migoto.deploy).toHaveBeenCalledExactlyOnceWith(wwmi.id, taskId, 'wwmi-dx12', { library: '', importer: corePackage.version })
  expect(panelEl.textContent).toContain(t('migoto.deployment.modeDeployed', { task: taskId }))
  expect(resourceStatus(root, coreLabel)).toBe(t('migoto.deployment.inDeployment'))
  cancel.click()
  await vi.waitFor(() => expect(deploy().disabled).toBe(false))
  expect(migoto.undeploy).toHaveBeenCalledExactlyOnceWith(wwmi.id, taskId, 'wwmi-dx12')
  expect(panel(root, 'local').textContent).toContain(originalRelease.version)

  // WWMI-DX12 取消后切回 DX11，核对保留下来的实际部署，而非仅核对下载缓存。
  at<HTMLInputElement>(root, 'input[value="dx11"]').click()
  await vi.waitFor(() => expect(panelEl.textContent).toContain(t('migoto.deployment.deployed', {
    task: taskId, library: dx11.library, importer: wwmi.name, version: dx11.importer,
  })))
  expect(resourceStatus(panelEl, reshadeLabel)).toBeUndefined()
  expect(downloads.enqueueLoaderRelease).not.toHaveBeenCalled()
})
