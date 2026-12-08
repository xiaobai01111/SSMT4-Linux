import { expect, test, vi } from 'vitest'
import type { GameInstallStatus, GameMaintenance, ProtonReply } from '../../../src/desktop/bridge'
import { mountInstall } from './installSurface'
import { button, installed, installStatus, notice, t } from './fixtures'

test('安装状态从读取到离线登记，保留真实路径并忽略旧代次维护记录', async () => {
  // 先制造一次尚未返回的读取，确保加载阶段没有过早开放刷新。
  const pending = Promise.withResolvers<ProtonReply<GameInstallStatus>>()
  const gameStatus = vi.fn(() => pending.promise)
  const { root } = await mountInstall({ gameStatus })
  const refresh = button(root, 'game.install.refreshStatus')
  expect(root.textContent).toContain(t('game.install.reading'))
  expect(refresh.disabled).toBe(true)
  // 已登记但离线不能降级成待安装，旧任务也不该锁住新安装的按钮。
  pending.resolve({ value: installStatus({
    installed: { ...installed, online: false, channel: '', quality: '' },
    containerLogs: { directory: '/logs/atlas', available: false },
    maintenance: { jobId: '42', action: 'verify', phase: 'running', processedFiles: 7, verifiedFiles: null, error: null },
  }) })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.install.registeredOffline')))
  expect(root.textContent).toContain(installed.gameDir)
  // Prefix 与容器日志是独立位置；日志尚未生成不会丢掉目录。
  expect(root.textContent).toContain(t('game.install.assignedPrefix'))
  expect(root.textContent).toContain(t('game.install.logsAbsent'))
  expect(root.textContent).toContain(t('game.release.defaultChannel'))
  expect(button(root, 'game.maintenance.verify').disabled).toBe(false)
  expect(refresh.disabled).toBe(false)
})

test('校验等待受理并显示宿主失败原因，刷新后能看见真实进度', async () => {
  let status = installStatus({ installed })
  const gameStatus = vi.fn(async () => ({ value: status }))
  const receipt = Promise.withResolvers<ProtonReply<GameMaintenance>>()
  const verifyGame = vi.fn(() => receipt.promise)
  const { root } = await mountInstall({ gameStatus, verifyGame })
  await vi.waitFor(() => expect(root.textContent).toContain(installed.version))
  // 校验只提交登记身份，不能把显示的磁盘目录作为操作目标。
  const verify = button(root, 'game.maintenance.verify')
  verify.click()
  await vi.waitFor(() => expect(verify.disabled).toBe(true))
  expect(verifyGame).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
  // 命令受理与校验结果分开；首次轮询才揭示文件不匹配。
  const failed = { jobId: installed.jobId, action: 'verify', phase: 'failed', verifiedFiles: null,
    error: '测试：第一个文件不匹配' } satisfies GameMaintenance
  status = installStatus({ installed, maintenance: failed })
  receipt.resolve({ value: { ...failed, phase: 'running', error: null } })
  await notice(failed.error)
  // 校验详情也能从安装页主动打开，不依赖瞬时后台通知。
  button(root, 'game.maintenance.viewDetails').click()
  await notice(t('game.maintenance.verifyFailed'))

  // 新任务进度来自刷新读取的回执，并重新锁定同一代安装的操作。
  status = installStatus({ installed, maintenance: { ...failed, phase: 'running', processedFiles: 7 } })
  const refresh = button(root, 'game.install.refreshStatus')
  await vi.waitFor(() => expect(refresh.disabled).toBe(false))
  refresh.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.maintenance.verifyingFiles', { n: '7' })))
  expect(verify.disabled).toBe(true)
})

test('卸载确认默认聚焦取消，拒绝请求后保留登记并可再次提交', async () => {
  let status = installStatus({ installed, containerLogs: { directory: '/logs/atlas', available: true } })
  const gameStatus = vi.fn(async () => ({ value: status }))
  const uninstallGame = vi.fn<() => Promise<ProtonReply<GameMaintenance>>>()
    .mockResolvedValueOnce({ error: 'private conflict', errorCode: 'GAME_OR_PREFIX_BUSY' })
  const { root } = await mountInstall({ gameStatus, uninstallGame })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.install.installed')))
  // 默认焦点落在取消，连按回车不能直接移除游戏文件。
  const uninstall = button(root, 'game.maintenance.uninstall')
  uninstall.click()
  await vi.waitFor(() => expect(document.activeElement).toBe(button(root, 'game.common.cancel')))
  expect(root.querySelector('#uninstall-target')?.textContent).toBe(installed.gameDir)
  button(root, 'game.common.cancel').click()
  expect(uninstallGame).not.toHaveBeenCalled()
  // 确认失败时必须重新查询登记，不能乐观删除安装卡片。
  await vi.waitFor(() => expect(uninstall.disabled).toBe(false))
  uninstall.click()
  await vi.waitFor(() => expect(root.querySelector('#uninstall-target')).not.toBeNull())
  button(root, 'game.maintenance.confirmUninstall').click()
  await notice(t('game.common.gameOrPrefixBusy'))
  await vi.waitFor(() => expect(uninstall.disabled).toBe(false))
  expect(uninstallGame).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
  expect(root.textContent).toContain(installed.gameDir)

  // 卸载成功撤销登记后，仍应显示原任务号的宿主结算通知。
  uninstallGame.mockImplementationOnce(async () => {
    const complete = { jobId: installed.jobId, action: 'uninstall', phase: 'complete',
      error: null, verifiedFiles: null } satisfies GameMaintenance
    status = installStatus({ maintenance: complete })
    return { value: { ...complete, phase: 'running' } }
  })
  uninstall.click()
  await vi.waitFor(() => expect(root.querySelector('#uninstall-target')).not.toBeNull())
  button(root, 'game.maintenance.confirmUninstall').click()
  await notice(t('game.maintenance.uninstallComplete'))
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.install.notYetInstalled')))
  expect(root.textContent).not.toContain(installed.gameDir)
})

// 发行资源状态与本地安装状态独立，补件预览以宿主回执为准。
test('安装页可审阅缺件，即使登记的主程序不在线；不以矛盾的页表授权写入', async () => {
  const token = 'cd'.repeat(16), missingPath = 'Assets/missing.bin'
  let repair: GameInstallStatus['repair'] = null
  const gameStatus = vi.fn(async () => ({ value: installStatus({ installed: { ...installed, online: false }, repair }) }))
  const repairPreview = vi.fn(async () => {
    repair = { phase: 'ready', jobId: installed.jobId, token, version: '2.4.0', missingFiles: 2, downloadBytes: 1048576 }
    return { value: { ok: true } }
  })
  const repairFiles = vi.fn(async () => ({ value: { items: [{ path: missingPath, kind: 'add' }], total: 1 } }))
  const repairApply = vi.fn()
  const { root } = await mountInstall({ gameStatus, repairPreview, repairFiles, repairApply, repairCancel: vi.fn() })
  const key = 'dataRecovery.gameVerify.'
  const preview = await vi.waitFor(() => {
    const action = button(root, key + 'preview')
    expect(action.disabled).toBe(false)
    return action
  })
  preview.click()
  // 页表缺项时显示故障但保留版本，不可按这份清单授权补件。
  await vi.waitFor(() => expect(root.textContent).toContain(t(key + 'filesUnavailable')))
  expect(root.textContent).toContain('2.4.0')
  expect(root.textContent).not.toContain(missingPath)
  expect(repairFiles).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId, token, 0)
  const confirm = button(root, key + 'apply')
  expect(confirm.disabled).toBe(true)
  confirm.click()
  expect(repairApply).not.toHaveBeenCalled()
})

test('安装状况故障通过通知重试，无可用发行版时仍可查看空的位置卡', async () => {
  let failure = true
  const gameStatus = vi.fn(async () => failure ? { error: '测试：登记暂时不可读' } : { value: installStatus() })
  const { root } = await mountInstall({ gameStatus })
  // 成功读到空状态和未读到状态不同，重试后应切换到空态说明。
  const alert = await notice('测试：登记暂时不可读')
  failure = false
  button(alert, 'game.common.retry').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.install.notYetInstalled')))
  expect(root.textContent).toContain(t('game.install.noRelease'))
  expect(root.textContent).toContain(t('game.install.noLocations'))
})

test('网页预览无法登记本机目录，也不会显示桌面文件选择器', async () => {
  const { root } = await mountInstall()
  // 网页没有原生目录权限，不能把浏览器草稿当作宿主登记。
  await notice(t('game.install.desktopOnly'))
  expect(root.textContent).not.toContain(t('game.import.chooseFolder'))
})
