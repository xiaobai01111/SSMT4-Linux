import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import { usePreferencesStore } from '@/stores/preferences'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { importedDirectory, installed, installStatus, notice } from '../games/fixtures'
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
  // 发行来源单选按钮使用相同译文，只在部署区按标签查找版本选择框；统一工作区无需切换标签页。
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

  // 修改草稿后须提示保存编辑，而不是继续显示缺少配置；同时保持已选部署版本且不重复读盘。
  const executable = field<HTMLInputElement>(root, 'migoto.bridge.executable')
  await setValue(executable, options.executable)
  expect([lib.value, imp.value]).toEqual([library, importer])
  expect(migoto.local.mock.calls).toEqual([[core], [gimi.id]])
  expect(migoto.releases).toHaveBeenCalledExactlyOnceWith(core)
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
  expect(migoto.deploy).toHaveBeenCalledExactlyOnceWith(gimi.id, taskId, 'dx11', packages)
  // 拒绝回执不能显示已部署；保留原选择让用户明确重试。
  pending.resolve(failure)
  const alert = await vi.waitFor(() => at(root, '[role="alert"]'))
  expectFailure(alert, 'migoto.deployment.deployFailed')
  expect(root.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId }))
  expect([lib.value, imp.value]).toEqual([library, importer])

  // 成功状态须展示宿主确认的任务号和两种资源包版本。
  deploy.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.deployment.deployDone')))
  expect(migoto.deploy).toHaveBeenNthCalledWith(2, gimi.id, taskId, 'dx11', packages)
  expect(root.textContent).toContain(t('migoto.deployment.deployed', { task: taskId, library, importer: gimi.name, version: importer }))
  expect(root.querySelector('[role="alert"]')).toBeNull()
})

test('C: 已登记的启动器仍须先关联有效游戏入口，部署沿用原任务', async () => {
  const migoto = withLocalPackages(snapshot)
  const launch = { ...installed, jobId: taskId, entryInPrefix: true } as const
  const body = { ...importedDirectory, jobId: taskId, associated: true }
  // 正文绑定与启动器共用任务号，但缺失正文入口仍不足以获得部署资格。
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

  // 恢复入口后使用同一份安装回执；不能靠重新登记游戏来解锁按钮。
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
  expect(migoto.undeploy).toHaveBeenCalledExactlyOnceWith(gimi.id, taskId, 'dx11')
  pending.resolve(failure)
  expectFailure(await vi.waitFor(() => at(root, '[role="alert"]')), 'migoto.deployment.undeployFailed')
  // 拒绝后仍保留旧部署，可由用户明确重试，而不是自动重复破坏性操作。
  expect(root.textContent).toContain(t('migoto.deployment.legacy', { task: taskId }))
  expect(undeploy.disabled).toBe(false)

  undeploy.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.deployment.undeployDone')))
  expect(migoto.undeploy.mock.calls).toEqual([[gimi.id, taskId, 'dx11'], [gimi.id, taskId, 'dx11']])
  expect(root.contains(undeploy)).toBe(false)
  expect(root.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId }))
  // 动作只移除部署到任务的文件，不等同于删除本地包缓存。
  const lib = field<HTMLSelectElement>(at(root, '.deploy-panel'), 'migoto.download.libraries')
  expect(Array.from(lib.options, option => option.value)).toContain(library)
})

test('取消部署区分原样保留与部分清理，重读的状态不会覆盖导入器草稿', async () => {
  const initial = { ...snapshot, importers: [{ ...gimi, deployment: { library, importer } }, srmi] }
  const migoto = withLocalPackages(initial)
  const partial = { ...failure, operationId: 'b-1-2', errorCode: 'MIGOTO_CLEANUP_PARTIAL' }
  migoto.undeploy.mockResolvedValueOnce({ ...failure, errorCode: 'MIGOTO_DEPLOYMENT_KEPT' }).mockResolvedValueOnce(partial)
  migoto.read.mockResolvedValueOnce(initial).mockResolvedValueOnce(snapshot)
  const { root, pinia } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { migoto } } })
  const executable = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.bridge.executable'))
  await setValue(executable, '/draft/Bridge.exe')
  const undeploy = action(root, 'migoto.deployment.undeploy')

  undeploy.click()
  expectFailure(await notice('无法安全移除 3DMigoto 部署'), 'migoto.cleanup.kept')
  expect(root.textContent).toContain(t('migoto.deployment.deployed', { task: taskId, library, importer: gimi.name, version: importer }))
  expect(migoto.read).toHaveBeenCalledOnce()
  expect(root.textContent).not.toContain(t('migoto.deployment.undeployDone'))

  // 原样保留不必复读；部分清理必须以新的快照区分仍在与已移除。
  undeploy.click()
  const warning = await notice('部分变更可能已经生效')
  expect(warning.textContent).toContain(partial.operationId)
  expect(warning.textContent).not.toContain(failure.error)
  await vi.waitFor(() => expect(root.textContent).toContain(t('migoto.deployment.notDeployed', { task: taskId })))
  expect(root.textContent).not.toContain(t('migoto.deployment.undeployDone'))
  expect(executable.value).toBe('/draft/Bridge.exe')
  expect(migoto.undeploy.mock.calls).toEqual([[gimi.id, taskId, 'dx11'], [gimi.id, taskId, 'dx11']])
  expect(migoto.read).toHaveBeenCalledTimes(2)

  // 语言切换只重译可读提示，日志仍使用同一次失败的编号。
  const language = localStorage.getItem('ssmt4.language')
  onTestFinished(() => {
    if (language === null) localStorage.removeItem('ssmt4.language')
    else localStorage.setItem('ssmt4.language', language)
  })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect((await notice('Some changes may already have been applied.')).textContent).toContain(partial.operationId)
})
