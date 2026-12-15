import { expect, test, vi } from 'vitest'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { installed, installStatus } from '../games/fixtures'
import { action, at, desktopDownloads, desktopMigoto, field, hostImporter, job, panel, restoreJobs, row, setValue, snapshot, t, taskId, version, wwmi, wwmiDx12 } from './fixtures'

const release = version('26.1211.0', { size: 55_116_288, sha256: 'd'.repeat(64) })

const compiler = version('v1.10.2611', { size: 32_522_444, sha256: 'e'.repeat(64) })

function runtime() {
  const mapping = hostImporter({ ...wwmi, gameName: '鸣潮', taskId, wwmiDx12 })
  const overtone = { version: release.version, game: 'wuwa', library: 'Wuthering Waves', argument: '-dx12',
    releaseUrl: 'https://example.invalid/release', dxgiSha256: 'a'.repeat(64), d3d12Sha256: 'b'.repeat(64), startSha256: 'c'.repeat(64) }
  // 新清单只替换只读登记，保留原版的完整依赖。
  mapping.capabilities.push({ mode: 'overtone', workspace: 'dx12', dependencies: [{ role: 'overtone', source: 'overtone', version: release.version, size: release.size, sha256: release.sha256 }] })
  const entry: MigotoSnapshot['importers'][number] = { ...mapping, dx12Status: undefined, overtone }
  return entry
}

async function mountMode(mode: 'dx12' | 'overtone', withCompiler = false) {
  const importer = runtime()
  if (withCompiler) {
    const deps = importer.capabilities?.find(item => item.mode === 'overtone')?.dependencies
    deps?.push({ role: 'compiler', source: 'overtone-dxc', version: compiler.version, size: compiler.size, sha256: compiler.sha256 })
  }
  const initial = { ...snapshot, importers: [importer] }
  const migoto = desktopMigoto(initial)
  migoto.releases.mockResolvedValue([release])
  const { downloads } = desktopDownloads()
  // 档案与安装回执属于同一任务，避免把安装状态缺失误判为本地资源未就绪。
  const gameStatus = vi.fn().mockResolvedValue({ value: installStatus({ gameId: wwmi.gameId, installed: { ...installed, jobId: taskId } }) })
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: mode } } })
  const openModAssets = vi.fn().mockResolvedValue({ path: '/native' })
  const { root, pinia } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: { ...migoto, openModAssets }, downloads: { ...downloads, gameStatus }, gameProfiles: { read } } },
  })
  // 等待档案回读，不能用首帧默认值断言旧模式是否被迁移。
  const radio = (value: string) => at<HTMLInputElement>(root, `fieldset input[type="radio"][value="${value}"]`)
  await vi.waitFor(() => expect(radio(mode).checked).toBe(true))
  restoreJobs(pinia)
  return { root, radio, migoto, importer, initial, openModAssets, downloads }
}

test('Overtone 单独展示桥接器程序，选择新路径后仍需应用', async () => {
  const { root, importer, migoto } = await mountMode('overtone')
  const bridge = at(root, '.bridge-program')
  expect(bridge.textContent).toContain(t('migoto.panel.configured'))
  expect(bridge.textContent).toContain(t('migoto.bridge.dx12Hint'))
  expect(at(bridge, 'bdi').textContent).toBe(importer.options.executable)
  // 新入口和部署前置检查应定位到同一个输入框，避免出现两份互不一致的路径。
  action(bridge, 'migoto.panel.replace').click()
  const input = field<HTMLInputElement>(root, 'migoto.bridge.executable')
  expect(input.closest('dialog')?.open).toBe(true)
  expect(document.activeElement).toBe(input)
  // 长目录和带哈希的文件名在预览中可完整复制，未保存前不能改动已有回执。
  const file = 'SSMT4-Linux-Bridge-80149.exe'
  const path = '/home/player/含 空格的目录/Windows/build/' + file
  await setValue(input, path)
  expect(at(bridge, 'bdi').textContent).toBe(path)
  expect(at(bridge, 'strong').textContent).toBe(file)
  expect(bridge.textContent).toContain(t('migoto.bridge.statusUnsaved'))
  // 清空草稿后不能继续把已保存的旧文件当成当前选择。
  await setValue(input, '')
  expect(bridge.querySelector('bdi')).toBeNull()
  expect(action(bridge, 'migoto.bridge.choose')).toBeTruthy()
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
})

test('旧 DX12 选择保持不可用，鸣潮可显式选择原版或 Overtone', async () => {
  const { root, radio, migoto } = await mountMode('dx12')
  expect(radio('dx12').disabled).toBe(true)
  expect(radio('wwmi-dx12').disabled).toBe(false)
  expect(radio('overtone').checked).toBe(false)
  expect(root.textContent).not.toContain('WWMI-DX12-RT')
  // 浏览新模式不能直接保存档案或发布部署。
  radio('overtone').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.overtone.hint')))
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
})

test('Overtone 同时下载独立编译器，两个收据齐备才能部署', async () => {
  const { root, downloads, migoto } = await mountMode('overtone', true)
  const deploy = () => action(root, 'migoto.deployment.deploy')
  expect(root.textContent).toContain('DirectX Shader Compiler')
  const button = await vi.waitFor(() => action(row(panel(root, 'releases'), release.version), 'migoto.download.action'))
  // 三件套的完成回调不能提前解锁部署，也不应要求 WWMI 或 ReShade。
  downloads.enqueueLoaderRelease.mockImplementation(async (source, tag) => {
    if (source === 'overtone-dxc') expect(deploy().disabled).toBe(true)
    migoto.local.mockImplementation(async id => [id === 'overtone' ? release : compiler])
    return { value: { ...job(source === 'overtone' ? '34' : '35', source, tag), phase: 'complete' } }
  })
  button.click()
  await vi.waitFor(() => expect(downloads.enqueueLoaderRelease.mock.calls).toEqual([
    ['overtone', release.version], ['overtone-dxc', compiler.version],
  ]))
  await vi.waitFor(() => expect(deploy().disabled).toBe(false))
})

test.each([false, true])('Overtone 单任务下载，只凭完整缓存回执部署（摘要正确：%s）', async valid => {
  const { root, importer, initial, migoto, openModAssets, downloads } = await mountMode('overtone')
  migoto.deploy.mockResolvedValue({ ...initial, importers: [{ ...importer, dx12Deployments: ['overtone'] }] })
  const deploy = () => action(root, 'migoto.deployment.deploy')
  // 不要求选择目录，也不引导用户前往发行页。只有显式点击下载才入队。
  expect(root.textContent).toContain('Overtone · DX12')
  expect(root.textContent).not.toContain('overtone-start.dll')
  expect(root.textContent).not.toContain(importer.overtone?.releaseUrl)
  expect(root.textContent).toContain(`/Game/${taskId}/Mod/DX12/Overtone/Library/Wuthering Waves`)
  expect(root.textContent).not.toContain('/Mod/DX12/Mods')
  expect(deploy().disabled).toBe(true)
  const download = await vi.waitFor(() => action(row(panel(root, 'releases'), release.version), 'migoto.download.action'))
  expect(downloads.enqueueLoaderRelease).not.toHaveBeenCalled()
  downloads.enqueueLoaderRelease.mockImplementation(async (source, tag) => {
    // 历史完成不保证本机正文仍然完整，前端应重新读取版本、长度和摘要。
    migoto.local.mockResolvedValue([valid ? release : { ...release, sha256: '0'.repeat(64) }])
    return { value: { ...job('34', source, tag), phase: 'complete' } }
  })
  download.click()
  await vi.waitFor(() => expect(downloads.enqueueLoaderRelease).toHaveBeenCalledExactlyOnceWith('overtone', release.version))
  expect(migoto.save).not.toHaveBeenCalled()
  expect(migoto.deploy).not.toHaveBeenCalled()
  if (!valid) {
    await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.download.componentConflict')))
    expect(deploy().disabled).toBe(true)
    return
  }
  // 不接受运行库路径随部署请求传递，也不借用其他模式的下载来源。
  await vi.waitFor(() => expect(deploy().disabled).toBe(false))
  deploy().click()
  await vi.waitFor(() => expect(migoto.deploy).toHaveBeenCalledExactlyOnceWith('wwmi', taskId, 'overtone', { library: '', importer: '' }))
  await vi.waitFor(() => expect(action(root, 'migoto.deployment.undeploy').disabled).toBe(false))
  // 页脚同样应定位到原生库，任务号超过安全整数时仍应保留全部数字。
  action(root, 'migoto.panel.openFolder').click()
  await vi.waitFor(() => expect(openModAssets).toHaveBeenCalledExactlyOnceWith(wwmi.gameId, taskId, 'overtone'))
})
