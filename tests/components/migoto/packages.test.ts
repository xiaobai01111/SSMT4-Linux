import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoVersion } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { action, at, core, desktopMigoto, expectFailure, failure, gimi, panel, row, t, version } from './fixtures'

test('本地与远程版本分别读取和重试，附件元数据决定每行操作', async () => {
  const localReply = Promise.withResolvers<MigotoVersion[] | IpcFailure>()
  const migoto = desktopMigoto()
  const installed = version('v1.1.0')
  migoto.local.mockReturnValueOnce(localReply.promise).mockResolvedValueOnce([version('v6.0.0')]).mockResolvedValueOnce([installed])
  // 远端包含已安装、无可信附件和可下载三种版本，不能统一渲染为下载操作。
  migoto.releases.mockResolvedValueOnce(failure).mockResolvedValueOnce([
    installed,
    version('v1.2.0-rc.1', { downloadable: false, publishedAt: '', size: 0 }),
    version('v2.0.0', { publishedAt: 'old-registry-date', size: 1048576 }),
  ])
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, bridgeConfigured: true, bridgeModified: false },
  })
  const local = panel(root, 'local'), releases = panel(root, 'releases')
  expect(local.textContent).toContain(t('migoto.download.loading'))
  // 远程出错不应该掩盖本地清单仍在读取的状态。
  const remoteAlert = await vi.waitFor(() => at(releases, '[role="alert"]'))
  expectFailure(remoteAlert, 'migoto.download.releasesFailed')
  action(remoteAlert, 'settings.retry').click()

  // 发行列表先到达时仍不能下载，等本地清单才能判断哪些版本已经发布。
  const download = await vi.waitFor(() => action(row(releases, 'v2.0.0'), 'migoto.download.action'))
  expect(download.disabled).toBe(true)
  expect(migoto.releases.mock.calls).toEqual([[core], [core]])
  expect(migoto.local.mock.calls).toEqual([[core], [gimi.id]])
  // 两个重试按钮只重查各自的清单，不能重置另一张已载入的表。
  localReply.resolve(failure)
  const localAlert = await vi.waitFor(() => at(local, '[role="alert"]'))
  expectFailure(localAlert, 'migoto.download.localFailed')
  action(localAlert, 'settings.retry').click()

  await vi.waitFor(() => expect(row(releases, installed.version).textContent).toContain(t('migoto.download.downloaded')))
  // 本地表既用于部署选项，也公开实际文件大小与 UTC 发布日。
  expect(row(local, installed.version).textContent).toContain('2 KiB')
  expect(at(row(local, installed.version), 'time').textContent).toBe('2026-02-02')
  expect(releases.querySelectorAll('tbody tr')).toHaveLength(3)
  expect(at(releases, '.package-panel__head .badge').textContent?.trim()).toBe('3')
  expect(row(releases, installed.version).querySelector('button')).toBeNull()
  // 没有日期和日期格式不合法都用占位符，但只有前者省略 time 元素。
  const unavailable = row(releases, 'v1.2.0-rc.1')
  expect(unavailable.textContent).toContain(t('migoto.download.unavailable'))
  expect(unavailable.querySelector('time, button, a')).toBeNull()
  expect(at(row(releases, 'v2.0.0'), 'time').textContent).toBe('—')
  expect(download.disabled).toBe(false)
  expect(migoto.local.mock.calls).toEqual([[core], [gimi.id], [core]])
})

test('切换包来源重新读取清单，迟到的成功和失败不能覆盖新清单', async () => {
  const oldLocal = Promise.withResolvers<MigotoVersion[]>()
  const oldReleases = Promise.withResolvers<MigotoVersion[]>()
  const migoto = desktopMigoto()
  migoto.local.mockResolvedValueOnce([]).mockReturnValueOnce(oldLocal.promise).mockResolvedValueOnce([version('v7.1.0')])
  migoto.releases.mockReturnValueOnce(oldReleases.promise).mockResolvedValueOnce([]).mockResolvedValueOnce([version('v2.5.0')])
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, bridgeConfigured: true, bridgeModified: false },
  })
  const local = panel(root, 'local'), releases = panel(root, 'releases')
  // 空清单是有效的宿主结果，和另一个清单仍在加载是不同状态。
  await vi.waitFor(() => expect(local.textContent).toContain(t('migoto.download.localEmpty')))
  expect(releases.textContent).toContain(t('migoto.download.loading'))

  at<HTMLInputElement>(root, `input[type="radio"][value="${gimi.id}"]`).click()
  await vi.waitFor(() => expect(local.textContent).toContain('v7.1.0'))
  expect(releases.textContent).toContain(t('migoto.download.releasesEmpty'))
  // 最初为部署预读的导入器清单晚到，不能覆盖用户选中来源后重读到的版本。
  oldLocal.resolve([version('v6.1.0')])
  await oldLocal.promise
  await nextTick()
  expect(local.textContent).not.toContain('v6.1.0')
  expect(local.textContent).toContain('v7.1.0')

  at<HTMLInputElement>(root, `input[type="radio"][value="${core}"]`).click()
  await vi.waitFor(() => expect(releases.textContent).toContain('v2.5.0'))
  // 返回核心库后旧请求可能失败，但不能用迟到错误覆盖新版本。
  oldReleases.reject(failure)
  await expect(oldReleases.promise).rejects.toBe(failure)
  await nextTick()
  expect(releases.querySelector('[role="alert"]')).toBeNull()
  expect(releases.textContent).toContain('v2.5.0')
  expect(local.textContent).toContain(t('migoto.download.localEmpty'))
  expect(migoto.releases.mock.calls).toEqual([[core], [gimi.id], [core]])
})
