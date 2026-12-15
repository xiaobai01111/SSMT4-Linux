import { expect, test, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoMode } from '@/features/games/launch'
import type { MigotoSnapshot, MigotoVersion } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { action, at, hostImporter, core, desktopMigoto, expectFailure, failure, gimi, panel, projectBunny, row, t, version, wwmi, wwmiDx12, zzmidx12 } from './fixtures'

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
    props: { bridge: migoto, importer: gimi, mode: 'dx11', bridgeConfigured: true, bridgeModified: false },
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

test('切换来源时保留已读取的本地清单，迟到的远程错误不能覆盖当前清单', async () => {
  const oldLocal = Promise.withResolvers<MigotoVersion[]>()
  const oldReleases = Promise.withResolvers<MigotoVersion[]>()
  const migoto = desktopMigoto()
  migoto.local.mockResolvedValueOnce([]).mockReturnValueOnce(oldLocal.promise)
  migoto.releases.mockReturnValueOnce(oldReleases.promise).mockResolvedValueOnce([]).mockResolvedValueOnce([version('v2.5.0')])
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer: gimi, mode: 'dx11', bridgeConfigured: true, bridgeModified: false },
  })
  const local = panel(root, 'local'), releases = panel(root, 'releases')
  // 空清单是有效的宿主结果，和另一个清单仍在加载是不同状态。
  await vi.waitFor(() => expect(local.textContent).toContain(t('migoto.download.localEmpty')))
  expect(releases.textContent).toContain(t('migoto.download.loading'))

  at<HTMLInputElement>(root, `input[type="radio"][value="${gimi.id}"]`).click()
  await vi.waitFor(() => expect(releases.textContent).toContain(t('migoto.download.releasesEmpty')))
  expect(local.textContent).toContain(t('migoto.download.loading'))

  at<HTMLInputElement>(root, `input[type="radio"][value="${core}"]`).click()
  await vi.waitFor(() => expect(releases.textContent).toContain('v2.5.0'))
  // 隐藏中的本地回执不能用到当前来源，但回到它时也不必再读一遍。
  oldLocal.resolve([version('v7.1.0')])
  await oldLocal.promise
  await nextTick()
  expect(local.textContent).toContain(t('migoto.download.localEmpty'))
  // 返回核心库后旧请求可能失败，但不能用迟到错误覆盖新版本。
  oldReleases.reject(failure)
  await expect(oldReleases.promise).rejects.toBe(failure)
  await nextTick()
  expect(releases.querySelector('[role="alert"]')).toBeNull()
  expect(releases.textContent).toContain('v2.5.0')
  expect(local.textContent).toContain(t('migoto.download.localEmpty'))
  expect(migoto.releases.mock.calls).toEqual([[core], [gimi.id], [core]])
  at<HTMLInputElement>(root, `input[type="radio"][value="${gimi.id}"]`).click()
  await vi.waitFor(() => expect(local.textContent).toContain('v7.1.0'))
  expect(migoto.local.mock.calls).toEqual([[core], [gimi.id]])
})

const shared = { ...projectBunny, package: 'projectbunny' as const }
const zzmi = hostImporter({ ...gimi, id: 'zzmi', gameId: 'zenless-zone-zero', dx12: { ...shared, adapter: zzmidx12 } })
const modeSources = [
  { mode: 'dx11', importer: zzmi, sources: [core, zzmi.id] },
  { mode: 'dx12', importer: zzmi, sources: [shared.package] },
  // 老清单只登记 DLL 摘要，可手选文件，但不能凭摘要拼出下载来源。
  { mode: 'dx12', importer: hostImporter({ ...zzmi, dx12: projectBunny }), sources: [] },
  // 鸣潮的 RT 登记是状态说明，不是可以下载的 DX12 后端。
  { mode: 'dx12', importer: wwmi, sources: [] },
  { mode: 'zzmidx12', importer: zzmi, sources: [shared.package, zzmidx12.id] },
  { mode: 'zzmidx12', importer: hostImporter({ ...zzmi, dx12: { ...projectBunny, adapter: zzmidx12 } }), sources: [zzmidx12.id] },
  // 共享库存在不代表每个使用它的适配器都已登记。
  { mode: 'zzmidx12', importer: hostImporter({ ...zzmi, dx12: shared }), sources: [] },
  // 原版需要普通 WWMI 包里的核心，而非 DX11 的 XXMI DLL。
  { mode: 'wwmi-dx12', importer: hostImporter({ ...wwmi, wwmiDx12 }), sources: [wwmiDx12.package, wwmi.id] },
  { mode: 'wwmi-dx12', importer: wwmi, sources: [] },
] satisfies { mode: MigotoMode, importer: MigotoSnapshot['importers'][number], sources: string[] }[]

test.each(modeSources)('$mode 只提供当前游戏登记的资源来源：$sources', async ({ mode, importer, sources }) => {
  const migoto = desktopMigoto()
  const { root } = await mountSurface(MigotoPackages, {
    props: { bridge: migoto, importer, mode, bridgeConfigured: true, bridgeModified: false },
  })
  expect(Array.from(root.querySelectorAll<HTMLInputElement>('input[type="radio"]'), input => input.value)).toEqual(sources)
  expect(root.querySelector<HTMLInputElement>('input[type="radio"]:checked')?.value).toBe(sources[0])
  const available = Boolean(sources.length || mode === 'dx12' && importer.dx12)
  expect(root.querySelector('h3')?.textContent).toBe(available ? t('migoto.panel.components') : undefined)
  expect(Boolean(root.querySelector('.deploy-panel'))).toBe(available)
  // 部署依赖已发布的本地包；只有用户当前选中的来源读取发行列表。
  expect(migoto.local.mock.calls).toEqual(sources.map(source => [source]))
  expect(migoto.releases.mock.calls).toEqual(sources.slice(0, 1).map(source => [source]))
  if (mode === 'wwmi-dx12' && sources.length) {
    at<HTMLInputElement>(root, `input[value="${importer.id}"]`).click()
    await nextTick()
    expect(at<HTMLInputElement>(root, 'input[type="radio"]:checked').value).toBe(importer.id)
    expect(migoto.local.mock.calls).toEqual([[wwmiDx12.package], [importer.id]])
    expect(migoto.releases.mock.calls).toEqual([[wwmiDx12.package], [importer.id]])
  }
})

test('切换模式后隐藏迟到清单；来源失效或换游戏后重新选择可见来源', async () => {
  const late = Promise.withResolvers<MigotoVersion[]>()
  const migoto = desktopMigoto()
  migoto.releases.mockImplementation(source => source === zzmidx12.id ? late.promise : Promise.resolve([version(shared.version)]))
  const props = shallowReactive({
    bridge: migoto, importer: zzmi as MigotoSnapshot['importers'][number], mode: 'zzmidx12' as MigotoMode,
    bridgeConfigured: true, bridgeModified: false,
  })
  const { root } = await mountSurface(MigotoPackages, { props })
  const selected = () => at<HTMLInputElement>(root, 'input[type="radio"]:checked').value
  const chooseAdapter = () => at<HTMLInputElement>(root, `input[value="${zzmidx12.id}"]`).click()
  expect(selected()).toBe(shared.package)
  chooseAdapter()
  await nextTick()
  expect(selected()).toBe(zzmidx12.id)

  // 适配器的网络回执晚于切换；同一游戏的通用 DX12 页不应显示它。
  props.mode = 'dx12'
  await vi.waitFor(() => expect(panel(root, 'releases').textContent).toContain(shared.version))
  late.resolve([version(zzmidx12.version)])
  await late.promise
  await nextTick()
  expect(selected()).toBe(shared.package)
  expect(panel(root, 'releases').textContent).not.toContain(zzmidx12.version)
  expect(migoto.local.mock.calls).toEqual([[shared.package], [zzmidx12.id], [shared.package]])
  expect(migoto.releases.mock.calls).toEqual([[shared.package], [zzmidx12.id], [shared.package]])

  props.mode = 'zzmidx12'
  await nextTick()
  expect(selected()).toBe(shared.package)
  chooseAdapter()
  await nextTick()
  migoto.local.mockClear()
  migoto.releases.mockClear()
  // 刷新清单可撤销适配器登记，不能用仍存在的共享库代替所选模式。
  props.importer = hostImporter({ ...zzmi, dx12: shared })
  await nextTick()
  expect(root.querySelector('.migoto-packages')).toBeNull()
  expect(migoto.local).not.toHaveBeenCalled()
  expect(migoto.releases).not.toHaveBeenCalled()

  props.importer = zzmi
  await nextTick()
  expect(selected()).toBe(shared.package)
  chooseAdapter()
  await nextTick()
  // 同一个导入器 ID 可在新清单中重新绑定游戏，来源选择不能随之迁移。
  props.importer = { ...zzmi, gameId: 'another-game' }
  await nextTick()
  expect(selected()).toBe(shared.package)
  expect(migoto.releases.mock.calls).toEqual([[shared.package], [zzmidx12.id], [shared.package]])
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
})
