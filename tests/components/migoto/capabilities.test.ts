import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import MigotoPackages from '@/components/settings/migoto/MigotoPackages.vue'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { mountSurface } from '../support/mount'
import { installed, installStatus } from '../games/fixtures'
import { action, at, desktopMigoto, gimi, options, snapshot, t, taskId, version } from './fixtures'

// 直接使用宿主投影，避免夹具生成逻辑掩盖页面对旧清单字段的依赖。
test('新导入器复用已有协议，下载与就绪检查使用宿主投影的包来源和固定摘要', async () => {
  // 不提供旧的 dx12 字段。发行包 ID 与协议、导入器均不相同。
  const importer: MigotoSnapshot['importers'][number] = {
    id: 'harbor-loader', name: 'Harbor', gameId: 'harbor', repo: 'example/harbor', options, taskId,
    capabilities: [{
      mode: 'zzmidx12', workspace: 'dx12', dependencies: [
        { role: 'projectbunny', source: 'harbor-lib', version: 'v1.0', size: 100, sha256: 'a'.repeat(64) },
        { role: 'adapter', source: 'harbor-addon', version: 'v2.0' },
      ],
    }],
  }
  const migoto = desktopMigoto()
  // 标签和长度相同也不足以匹配已更新的发行附件。
  migoto.local.mockImplementation(async source => source === 'harbor-lib'
    ? [version('v1.0', { size: 100, sha256: 'b'.repeat(64) })] : [version('v2.0')])
  const { root } = await mountSurface(MigotoPackages, {
    props: { importer, bridge: migoto, mode: 'zzmidx12', bridgeConfigured: true, bridgeModified: false },
  })
  await vi.waitFor(() => expect(at(root, '.readiness-list').textContent).toContain(t('migoto.download.componentConflict')))
  // 一项冲突不能阻止另一项的本地盘点，但部署按钮必须保持禁用。
  expect(migoto.local.mock.calls).toEqual([['harbor-lib'], ['harbor-addon']])
  expect(action(root, 'migoto.deployment.deploy').disabled).toBe(true)
})

test('浏览失效模式可撤销受管文件，不会覆盖已保存的其他运行模式', async () => {
  // 此导入器只声明 DX11，回执仍保留曾经可用的原版 DX12。
  const importer: MigotoSnapshot['importers'][number] = {
    ...gimi, dx12Deployments: ['wwmi-dx12'], staleDeployments: ['wwmi-dx12'],
  }
  const migoto = desktopMigoto({ ...snapshot, importers: [importer] })
  migoto.undeploy.mockResolvedValue({ ...snapshot, importers: [gimi] })
  const read = vi.fn().mockResolvedValue({ value: { launch: { migotoMode: 'dx11', migotoEnabled: false } } })
  const status = installStatus({ gameId: importer.gameId, installed: { ...installed, jobId: taskId } })
  const downloads = { gameStatus: vi.fn().mockResolvedValue({ value: status }) }
  const { root } = await mountSurface(MigotoSettings, {
    globals: { ssmt4Desktop: { modManagement: migoto, downloads, gameProfiles: { read } } },
  })
  // 即使未选中过失效的模式，管理页仍可根据部署回执找到它。
  const mode = await vi.waitFor(() => at<HTMLInputElement>(root, '.mode-picker input[value="wwmi-dx12"]'))
  mode.click()
  await nextTick()
  expect(at(root, '.deploy-panel').textContent).toContain(t('migoto.deployment.stale'))
  expect(action(root, 'migoto.mode.save').disabled).toBe(true)
  action(root, 'migoto.deployment.undeploy').click()
  await vi.waitFor(() => expect(migoto.undeploy).toHaveBeenCalledWith(importer.id, taskId, 'wwmi-dx12'))
  expect(migoto.deploy).not.toHaveBeenCalled()
})

test('已没有当前导入器时仅按旧游戏、任务和模式撤销', async () => {
  const retired = { gameId: 'harbor', taskId, mode: 'wwmi-dx12' as const }
  // 模拟清单最后一个游戏被移除，回执成功后也不恢复任何映射。
  const empty = { ...snapshot, importers: [] }
  const migoto = desktopMigoto({ ...empty, retiredDeployments: [retired] })
  migoto.undeployRetired.mockResolvedValue(empty)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })
  // 撤销入口不能依赖资源加载或临时补出一个可部署的导入器。
  const button = await vi.waitFor(() => action(root, 'migoto.deployment.undeploy'))
  expect(root.textContent).toContain(retired.gameId)
  expect(root.textContent).toContain(taskId)
  button.click()
  await nextTick()
  expect(migoto.undeployRetired).not.toHaveBeenCalled()
  action(at(root, 'dialog[open]'), 'migoto.panel.remove').click()
  await vi.waitFor(() => expect(root.contains(button)).toBe(false))
  expect(migoto.undeployRetired.mock.calls).toEqual([[retired.gameId, taskId, retired.mode]])
  expect(migoto.undeploy).not.toHaveBeenCalled()
  expect(migoto.local).not.toHaveBeenCalled()
})
