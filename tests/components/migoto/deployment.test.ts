import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { importedDirectory, installed, installStatus } from '../games/fixtures'
import { action, at, core, desktopMigoto, expectFailure, failure, field, gimi, options, setValue, snapshot, srmi, t, taskId, version } from './fixtures'

const library = 'v1.3.0', importer = 'v7.2.1'
function withLocalPackages(initial: MigotoSnapshot) {
  const migoto = desktopMigoto(initial)
  // 部署选项取自本地已发布的资源，不应采用只存在于远程发行列表的版本。
  migoto.local.mockImplementation(async source => source === core ? [version('v1.2.0'), version(library)] : [version(importer)])
  migoto.releases.mockResolvedValue([version('v9.0.0')])
  return migoto
}

test('仅保存 Bridge 后才能部署所选本地包；失败重试使用相同选择', async () => {
  const migoto = withLocalPackages({ ...snapshot, importers: [{ ...gimi, options: { ...options, executable: '' } }, srmi] })
  const configured = { ...snapshot, importers: [gimi, srmi] }
  const packages = { library, importer }
  const deployed = { ...configured, importers: [{ ...gimi, deployment: packages }, srmi] }
  const pending = Promise.withResolvers<MigotoSnapshot | IpcFailure>()
  migoto.save.mockResolvedValueOnce({ ...snapshot, importers: [srmi] }).mockResolvedValueOnce(configured)
  migoto.deploy.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(deployed)
  const value = installStatus({ gameId: gimi.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value }) }
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto, downloads } } })
  // 发行来源单选按钮使用相同译文，只在部署区按标签查找版本选择框。
  const deployment = await vi.waitFor(() => at(root, '.deploy-panel'))
  const lib = field<HTMLSelectElement>(deployment, 'migoto.download.libraries')
  const imp = field<HTMLSelectElement>(deployment, 'migoto.download.package', { importer: gimi.name })
  const deploy = action(deployment, 'migoto.deployment.deploy')
  // 同时等待两个本地清单；只出现核心库列表还不能构成部署组合。
  await vi.waitFor(() => expect(lib.disabled || imp.disabled).toBe(false))
  expect(Array.from(lib.options, option => option.value)).toEqual(['', 'v1.2.0', library])
  expect(Array.from(imp.options, option => option.value)).toEqual(['', importer])
  expect(deploy.disabled).toBe(true)
  // 选齐版本也不足以部署，宿主还必须确认 Bridge 路径。
  await setValue(lib, library, 'change')
  await setValue(imp, importer, 'change')
  expect(root.textContent).toContain(t('migoto.deployment.bridgeMissing'))
  expect(deploy.disabled).toBe(true)

  // 修改草稿后须提示保存编辑，而不是继续显示缺少配置。
  const executable = field<HTMLInputElement>(root, 'migoto.bridge.executable')
  await setValue(executable, options.executable)
  expect(root.textContent).toContain(t('migoto.deployment.bridgeUnsaved'))
  deploy.click()
  expect(migoto.deploy).not.toHaveBeenCalled()
  const save = action(root, 'migoto.actions.save')
  save.click()
  await vi.waitFor(() => expect(at(root, '[role="alert"]').textContent).toContain(t('migoto.saveFailed')))
  // 回执未包含待保存的导入器，不能切走该导入器、接受新路径或开放部署。
  expect(executable.value).toBe(options.executable)
  expect(root.textContent).toContain(t('migoto.deployment.bridgeUnsaved'))
  expect(deploy.disabled).toBe(true)
  save.click()
  await vi.waitFor(() => expect(deploy.disabled).toBe(false))
  expect(migoto.save).toHaveBeenNthCalledWith(2, { importer: gimi.id, settings: options })

  // 部署期间锁住选择与按钮，避免二次提交或改变在途版本。
  deploy.click()
  await nextTick()
  expect(root.textContent).toContain(t('migoto.deployment.deploying'))
  expect(lib.disabled && imp.disabled && deploy.disabled).toBe(true)
  deploy.click()
  expect(migoto.deploy).toHaveBeenCalledExactlyOnceWith(gimi.id, packages)
  // 拒绝回执不能显示已部署；保留原选择让用户明确重试。
  pending.resolve(failure)
  const alert = await vi.waitFor(() => at(root, '[role="alert"]'))
  expectFailure(alert, 'migoto.deployment.deployFailed')
  expect(root.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId }))
  expect([lib.value, imp.value]).toEqual([library, importer])

  // 成功状态须展示宿主确认的任务号和两种资源包版本。
  deploy.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.deployment.deployDone')))
  expect(migoto.deploy).toHaveBeenNthCalledWith(2, gimi.id, packages)
  expect(root.textContent).toContain(t('migoto.deployment.deployed', { task: taskId, library, importer: gimi.name, version: importer }))
  expect(root.querySelector('[role="alert"]')).toBeNull()
})

test('C: 已登记的启动器仍须先关联有效游戏入口，部署沿用原任务', async () => {
  const migoto = withLocalPackages(snapshot)
  const launch = { ...installed, jobId: taskId, entryInPrefix: true } as const
  const body = { ...importedDirectory, jobId: taskId, associated: true }
  const value = installStatus({ gameId: gimi.gameId, installed: launch, imported: { ...body, entry: '' } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value }) }
  const packages = { library, importer }
  migoto.deploy.mockResolvedValue({ ...snapshot, importers: [{ ...gimi, deployment: packages }, srmi] })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto, downloads } } })
  const panel = await vi.waitFor(() => at(root, '.deploy-panel'))
  const lib = field<HTMLSelectElement>(panel, 'migoto.download.libraries')
  const imp = field<HTMLSelectElement>(panel, 'migoto.download.package', { importer: gimi.name })
  const deploy = action(panel, 'migoto.deployment.deploy')
  await vi.waitFor(() => expect(lib.disabled || imp.disabled).toBe(false))
  await setValue(lib, library, 'change')
  await setValue(imp, importer, 'change')
  expect(panel.textContent).toContain(t('game.launch.publisherBodyRequired'))
  expect(deploy.disabled).toBe(true)
  deploy.click()
  expect(migoto.deploy).not.toHaveBeenCalled()

  downloads.gameStatus.mockResolvedValue({ value: { ...value, imported: body } })
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(deploy.disabled).toBe(false))
  deploy.click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('migoto.deployment.deployed', { task: taskId, library, importer: gimi.name, version: importer })))
})

test('取消旧版部署以宿主回执为准，不会移除已下载的资源包', async () => {
  const migoto = withLocalPackages({ ...snapshot, importers: [{ ...gimi, deployment: { library: '', importer: '' } }, srmi] })
  const pending = Promise.withResolvers<MigotoSnapshot | IpcFailure>()
  migoto.undeploy.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(snapshot)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto } } })
  const undeploy = await vi.waitFor(() => action(root, 'migoto.deployment.undeploy'))
  // 旧手动部署没有两个版本号，仍应识别为已部署而非未部署。
  expect(root.textContent).toContain(t('migoto.deployment.legacy', { task: taskId }))
  expect(migoto.undeploy).not.toHaveBeenCalled()

  // 取消部署是显式破坏性操作，不得因读取旧记录而自动发起。
  undeploy.click()
  await nextTick()
  expect(root.textContent).toContain(t('migoto.deployment.undeploying'))
  expect(undeploy.disabled).toBe(true)
  undeploy.click()
  expect(migoto.undeploy).toHaveBeenCalledExactlyOnceWith(gimi.id)
  pending.resolve(failure)
  expectFailure(await vi.waitFor(() => at(root, '[role="alert"]')), 'migoto.deployment.undeployFailed')
  // 拒绝后仍保留旧部署，可由用户明确重试，而不是自动重复破坏性操作。
  expect(root.textContent).toContain(t('migoto.deployment.legacy', { task: taskId }))
  expect(undeploy.disabled).toBe(false)

  undeploy.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.deployment.undeployDone')))
  expect(migoto.undeploy.mock.calls).toEqual([[gimi.id], [gimi.id]])
  expect(root.contains(undeploy)).toBe(false)
  expect(root.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId }))
  // 动作只移除部署到任务的文件，不等同于删除本地包缓存。
  const lib = field<HTMLSelectElement>(at(root, '.deploy-panel'), 'migoto.download.libraries')
  expect(Array.from(lib.options, option => option.value)).toContain(library)
})
