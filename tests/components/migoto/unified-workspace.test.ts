import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import { mountSurface } from '../support/mount'
import { installed, installStatus } from '../games/fixtures'
import { action, at, hostImporter, core, desktopMigoto, field, gimi, options, panel, projectBunny, setValue, snapshot, t, taskId, version, wwmi, wwmiDx12, zzmidx12 } from './fixtures'

test('统一工作区移除平级标签页，同时展示全局影响、浏览与已保存模式区分及默认折叠的高级设置', async () => {
  const sharedDx12 = { ...projectBunny, package: 'projectbunny' as const, adapter: zzmidx12 }
  const importer = hostImporter({ ...gimi, dx12: sharedDx12, options: { ...options, executable: '' } })
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  migoto.local.mockResolvedValue([])
  migoto.releases.mockResolvedValue([version('v1.5.0')])
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: false } } })
  const status = installStatus({ gameId: importer.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: status }) }

  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read } } },
  })

  await vi.waitFor(() => expect(root.querySelector('.game-heading')).not.toBeNull())
  // 取消原有的三个平级标签页导航。
  expect(root.querySelector(`nav[aria-label="${t('migoto.workspace.navigation')}"]`)).toBeNull()
  expect(root.querySelector('button[id$="-nav-setup"], button[id$="-nav-resources"], button[id$="-nav-runtime"]')).toBeNull()

  // 全局管理明确说明全局开关与单游戏开关的区别及关闭全局开关对托管部署的影响。
  expect(root.textContent).toContain(t('migoto.global.description'))
  expect(root.textContent).toContain(t('migoto.global.disableImpact'))

  // 标题给出下一步，组件与部署保持可见，详细面板默认关闭。
  const overview = at(root, '.game-heading')
  expect(at<HTMLInputElement>(overview, 'input').checked).toBe(false)
  expect(at(root, '.mode-button').textContent).toContain('GIMI · DX11')
  expect(at(root, '.deployment-summary').textContent).toContain(t('migoto.workspace.notDeployedShort'))
  const bridge = at(root, '.bridge-program')
  expect(bridge.textContent).toContain(t('migoto.bridge.statusMissing'))
  expect(bridge.textContent).not.toContain(t('migoto.bridge.dx12Hint'))
  expect(action(bridge, 'migoto.bridge.choose').disabled).toBe(false)
  expect(at(root, '.component-table').querySelectorAll('tbody tr')).toHaveLength(2)
  expect(root.querySelector('dialog[open]')).toBeNull()
  expect(overview.textContent).toContain(t('migoto.workspace.nextConfigureBridge'))

  // 远程发行列表与高级设置默认折叠，不占据首屏主要空间。
  const releases = panel(root, 'releases') as HTMLDetailsElement
  expect(releases.open).toBe(false)
  action(root, 'migoto.panel.advanced').click()
  const advanced = at<HTMLDetailsElement>(root, 'details.advanced-section')
  expect(advanced.closest('dialog')?.open).toBe(true)
  expect(advanced.open).toBe(true)
  advanced.closest('dialog')?.close()
  expect(advanced.textContent).toContain(t('migoto.bridge.method'))
  expect(advanced.textContent).toContain(t('migoto.bridge.priority'))
  expect(advanced.textContent).toContain(t('migoto.bridge.delay'))
  expect(advanced.textContent).toContain(t('migoto.advanced.hunting'))

  // 未满足的部署条件直接给出配置入口，点击可定位对应配置或展开下载列表。
  const deployPanel = at(root, '.deploy-panel')
  expect(deployPanel.textContent).toContain(t('migoto.deployment.semanticsHint'))
  expect(deployPanel.textContent).toContain(t('migoto.deployment.prerequisitesTitle'))
  action(root, 'migoto.panel.deploy').click()
  expect(deployPanel.closest('dialog')?.open).toBe(true)
  const goBridge = action(deployPanel, 'migoto.deployment.goBridge')
  goBridge.click()
  await nextTick()
  expect(document.activeElement).toBe(field<HTMLInputElement>(root, 'migoto.bridge.executable'))

  // 跨面板定位要先关闭前一个模态框，防止新输入框被背景焦点约束拦截。
  expect(deployPanel.closest('dialog')?.open).toBe(false)
  at<HTMLDialogElement>(root, 'dialog[open]').close()
  // 点击资源就绪行的「查看与下载」应展开远程发行列表。
  action(root, 'migoto.download.manageSource').click()
  await nextTick()
  expect(releases.open).toBe(true)
  expect(releases.closest('dialog')?.open).toBe(true)
  releases.closest('dialog')?.close()
  at<HTMLButtonElement>(root, '.mode-button').click()

  // 切换浏览模式为 ZZMIDX12：明确区分正在浏览与已保存模式，且固定版本资源不提供版本下拉框。
  at<HTMLInputElement>(root, '.mode-picker input[value="zzmidx12"]').click()
  await nextTick()
  expect(overview.textContent).toContain(t('migoto.workspace.nextSaveMode'))
  expect(root.textContent).toContain(t('migoto.workspace.browsingDiffHint', {
    browsing: 'ZZMIDX12 · DX12',
    saved: 'GIMI · DX11',
  }))
  expect(root.querySelector('details.advanced-section')).toBeNull()
  const verifyDetails = at<HTMLDetailsElement>(root, 'details.verification-disclosure')
  expect(verifyDetails.open).toBe(false)
  expect(root.textContent).toContain(t('migoto.download.fixedVersionTag'))
  expect(deployPanel.querySelectorAll('select')).toHaveLength(0)

  // 修改 Bridge 草稿后，部署前置条件与依赖检测均提供保存入口指引。
  await setValue(field<HTMLInputElement>(root, 'migoto.bridge.executable'), options.executable)
  expect(action(deployPanel, 'migoto.deployment.goSaveDraft')).toBeTruthy()
  expect(action(at(root, '.mode-check'), 'migoto.deployment.goSaveDraft')).toBeTruthy()
})

test('已部署但当前不可用的模式保留取消部署入口与明确说明', async () => {
  const importer = { ...wwmi, gameName: '鸣潮', taskId, dx12Deployments: ['wwmi-dx12'] as const }
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  migoto.undeploy.mockResolvedValue({ ...snapshot, importers: [{ ...wwmi, taskId, dx12Deployments: [] }] })
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12', migotoEnabled: false } } })
  const status = installStatus({ gameId: importer.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: status }) }

  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read } } },
  })

  // 停止登记的模式不再允许部署，但仍有受管文件需要原入口清退。
  const deployPanel = await vi.waitFor(() => at(root, '.deploy-panel'))
  expect(deployPanel.textContent).toContain(t('migoto.deployment.unavailableNotice'))
  expect(at(root, '.game-heading').textContent).toContain(t('migoto.workspace.nextUnavailableDeployed'))
  const undeploy = action(deployPanel, 'migoto.deployment.undeploy')
  expect(undeploy.disabled).toBe(false)
  undeploy.click()
  await vi.waitFor(() => expect(migoto.undeploy).toHaveBeenCalledExactlyOnceWith(wwmi.id, taskId, 'wwmi-dx12'))
})

test('已部署但游戏未开启 Mod 时明确区分部署与启用状态；旧版 DX12 缺失本地 DLL 提供定位入口', async () => {
  const deployedGimi = hostImporter({ ...gimi, dx12: projectBunny, deployment: { library: 'v1.0.0', importer: 'v2.0.0' } })
  const migoto = desktopMigoto({ ...snapshot, importers: [deployedGimi] })
  migoto.local.mockResolvedValue([version('v1.0.0')])
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: false } } })
  const status = installStatus({ gameId: deployedGimi.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: status }) }

  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read } } },
  })

  // 已部署不代表已启用，下一步指引仍以游戏中保存的开关为准。
  const overview = await vi.waitFor(() => at(root, '.game-heading'))
  expect(at(root, '.deployment-summary').textContent).toContain(t('migoto.panel.deployed'))
  expect(at(root, '.game-path').textContent).toContain(installed.gameDir)
  // 已部署时版本列来自部署收据，即便本地缓存只有另一个版本。
  expect(at(root, '.component-table').textContent).toContain('v2.0.0')
  expect(at<HTMLInputElement>(overview, 'input').checked).toBe(false)
  expect(overview.textContent).toContain(t('migoto.workspace.nextEnableInGame'))

  // 切换到旧版 ProjectBunny DX12 且未配置本地 DLL，点击定位入口应聚焦到 d3d12.dll 输入框。
  at<HTMLInputElement>(root, '.mode-picker input[value="dx12"]').click()
  await nextTick()
  const deployPanel = at(root, '.deploy-panel')
  action(deployPanel, 'migoto.deployment.goDx12Library').click()
  await nextTick()
  expect(document.activeElement).toBe(field<HTMLInputElement>(root, 'migoto.mode.dx12Library'))
})

test('WWMI-DX12 展示受管资源就绪状态且不混淆核心版本选择与固定版本资源', async () => {
  // 只为核心准备一个可选版本；清单固定的原版和 ReShade 不走这份缓存列表。
  const reshade = { version: '6.8.0', size: 1000, sha256: 'a'.repeat(64), runtimeSha256: 'b'.repeat(64) }
  const managedWwmi = hostImporter({ ...wwmi, gameName: '鸣潮', taskId, wwmiDx12: { ...wwmiDx12, reshade } })
  const migoto = desktopMigoto({ ...snapshot, importers: [managedWwmi] })
  migoto.local.mockImplementation(async source => source === wwmi.id ? [version('v7.2.1')] : [])
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'wwmi-dx12', migotoEnabled: true } } })
  const status = installStatus({ gameId: managedWwmi.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: status }) }

  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read } } },
  })

  await vi.waitFor(() => expect(root.querySelector('.readiness-list')).not.toBeNull())
  const readiness = at(root, '.readiness-list')
  expect(readiness.textContent).toContain(t('migoto.download.wwmiDx12Original'))
  expect(readiness.textContent).toContain(t('migoto.download.reshadeAddon'))
  expect(readiness.textContent).toContain(t('migoto.panel.cached'))
  expect(readiness.textContent).toContain('v7.2.1')
  // 只有 WWMI 核心包有版本选择框，固定版本的原版和 ReShade 没有无意义的下拉框。
  const selects = at(root, '.deploy-panel').querySelectorAll('select')
  expect(selects).toHaveLength(1)
  expect(at<HTMLInputElement>(root, '.game-heading input').checked).toBe(true)
  expect(migoto.local.mock.calls.map(([source]) => source)).toContain(core === 'xxmi-libs' ? wwmi.id : core)
})
