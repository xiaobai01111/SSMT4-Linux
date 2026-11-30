import { expect, test, vi } from 'vitest'
import { h } from 'vue'
import GameInstallSettings from '../../../src/components/games/GameInstallSettings.vue'
import { useGameInstallStatus } from '../../../src/composables/useGameInstallStatus'
import type { GameInstallStatus, GameMaintenance, ProtonReply } from '../../../src/desktop'
import { mountSurface } from '../support/mount'
import { button, installed, installStatus, notice, t } from './fixtures'

function mountInstall(downloads: Record<string, unknown>) {
  // 保持安装页和真实父级一致：刷新只查询宿主，不把命令受理当成安装快照。
  return mountSurface({ setup() {
    const { status, reading, readError, refresh } = useGameInstallStatus(() => 'atlas')
    return () => h(GameInstallSettings, { gameId: 'atlas', gameName: 'Atlas', status: status.value,
      reading: reading.value, readError: readError.value, refresh })
  } }, { globals: { ssmt4Desktop: { downloads } } })
}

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
