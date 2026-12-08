import { expect, test, vi } from 'vitest'
import HomeView from '../../../src/views/HomeView.vue'
import type { GameSession, IpcFailure } from '../../../src/desktop/bridge'
import type { GameCaptureWarning } from '../../../src/shared/diagnostics/game-capture-warning'
import { mountSurface } from '../support/mount'
import { button, importedDirectory, installed, installStatus, notice, resource, t } from './fixtures'

function host(downloads = { gameStatus: vi.fn(async () => ({ value: installStatus({ installed }) })) }) {
  return {
    downloads,
    gameResources: { list: async () => [resource()], artwork: async () => null },
    homeGames: async () => ({ ids: ['atlas'], selected: 'atlas' }),
  }
}

test('启动和终止使用宿主阶段与令牌，退出故障与日志损失分开提示', async () => {
  let session: GameSession = { phase: 'idle' }
  const launchReply = Promise.withResolvers<IpcFailure & { captureWarnings: GameCaptureWarning[] }>()
  const stopReply = Promise.withResolvers<{ value: { completed: true } }>()
  const launch = vi.fn(() => launchReply.promise), stop = vi.fn(() => stopReply.promise)
  const { root } = await mountSurface(HomeView, { globals: { ssmt4Desktop: { ...host(), gameProfiles: {
    read: async () => ({ value: null }), session: async () => ({ value: session }), launch, stop,
  } } } })
  // 已安装游戏不依赖手写主程序入口，宿主确认空闲后才可启动。
  const idle = await vi.waitFor(() => button(root, 'game.launch.start'))
  idle.click()
  await vi.waitFor(() => expect(button(root, 'game.launch.starting').disabled).toBe(true))
  expect(launch).toHaveBeenCalledExactlyOnceWith('atlas')

  // 模拟主窗口重新获得焦点时的真实查询，而不是在 UI 中手动设置运行阶段。
  session = { phase: 'running', token: 'atlas-session-5' }
  window.dispatchEvent(new Event('focus'))
  const running = await vi.waitFor(() => button(root, 'game.launch.stop'))
  // 终止根据本次查询拿到的会话令牌，不根据游戏名猜测进程。
  running.click()
  await vi.waitFor(() => expect(button(root, 'game.launch.stopping').disabled).toBe(true))
  expect(stop).toHaveBeenCalledExactlyOnceWith('atlas', 'atlas-session-5')
  // 收尾阶段即使终止请求还在等待，也要换成准确的不可操作状态。
  session = { phase: 'finishing', token: 'atlas-session-5' }
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(button(root, 'game.launch.finishing').disabled).toBe(true))
  session = { phase: 'idle' }
  stopReply.resolve({ value: { completed: true } })
  launchReply.resolve({ error: '测试：启动进程退出失败', captureWarnings: [{ kind: 'writerDropped', count: 3 }] })
  // 同一次退出可报告两种问题，日志缺失不能覆盖启动错误。
  await notice('测试：启动进程退出失败')
  const warning = await notice(t('game.capture.writerDropped'))
  expect(warning.textContent).toContain('3')
  await vi.waitFor(() => expect(button(root, 'game.launch.start').disabled).toBe(false))
})

test('状态未知不可启动，安装对话框关闭后重新读取安装登记', async () => {
  const desktop = host()
  const sessionReply = Promise.withResolvers<IpcFailure>()
  const { root } = await mountSurface(HomeView, { globals: { ssmt4Desktop: { ...desktop, gameProfiles: {
    read: async () => ({ value: null }), session: () => sessionReply.promise,
  } } } })
  // 读取中与失败都不是空闲，即使已有安装也不能发出启动。
  await vi.waitFor(() => expect(button(root, 'game.launch.checking').disabled).toBe(true))
  sessionReply.resolve({ error: 'private session transport detail', operationId: 'cafe-1-2' })
  await vi.waitFor(() => expect(button(root, 'game.launch.statusUnavailable').disabled).toBe(true))
  const alert = await notice(t('game.launch.readStatusFailed'))
  expect(alert.textContent).toContain('cafe-1-2')
  expect(alert.textContent).not.toContain('private session transport detail')
  // 安装面板可以独立管理登记，退出面板后首页必须重新同步。
  button(root, 'game.home.manageInstall').click()
  await vi.waitFor(() => expect(root.querySelector('dialog')?.open).toBe(true))
  expect(root.querySelector('#editor-chapter')?.textContent).toBe(t('game.settings.installTab'))
  const reads = desktop.downloads.gameStatus.mock.calls.length
  button(root, 'game.common.close').click()
  await vi.waitFor(() => expect(root.querySelector('dialog')).toBeNull())
  expect(desktop.downloads.gameStatus.mock.calls.length).toBeGreaterThan(reads)
})

test('Dock 和游戏资料区分普通导入离线与官方启动器就绪', async () => {
  let status = installStatus({ imported: importedDirectory })
  const desktop = host({ gameStatus: vi.fn(async () => ({ value: status })) })
  const launch = vi.fn().mockResolvedValue({ value: { completed: true } })
  const launchPublisher = vi.fn().mockResolvedValue({ value: { completed: true } })
  const { root } = await mountSurface(HomeView, { globals: { ssmt4Desktop: { ...desktop, gameProfiles: {
    read: async () => ({ value: { launch: { executable: '/old/custom' } } }), session: async () => ({ value: { phase: 'idle' } }), launch, launchPublisher,
  } } } })
  // 启动只发送游戏标识；已配置的自定义路径不能绕过后续的导入状态检查。
  const play = await vi.waitFor(() => button(root, 'game.launch.start'))
  play.click()
  await vi.waitFor(() => expect(play.disabled).toBe(false))
  expect(launch).toHaveBeenCalledExactlyOnceWith('atlas')

  for (const state of ['offline', 'missingEntry', 'accessDenied', 'unknown'] as const) {
    status = installStatus({ imported: { ...importedDirectory, state } })
    window.dispatchEvent(new Event('focus'))
    await vi.waitFor(() => button(root, `game.import.${state}`))
    expect(root.textContent).not.toContain(t('game.launch.start'))
    expect(root.textContent).not.toContain(t('game.settings.installTab'))
  }

  // 关联正文权限被拒绝时，已核实的 C: 启动器依然独立可用。
  status = installStatus({ installed: { ...installed, entryInPrefix: true },
    imported: { ...importedDirectory, state: 'accessDenied', associated: true, jobId: installed.jobId } })
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(button(root, 'game.launch.start').disabled).toBe(false))
  button(root, 'game.settings.title').click()
  await vi.waitFor(() => {
    expect(root.querySelector('.editor-content')?.textContent).toContain(t('game.import.launcherReady'))
    expect(root.querySelector('.editor-rail')?.textContent).toContain(t('game.import.accessDenied'))
  })
  expect(root.textContent).not.toContain(installed.version)
  // 安装页的发行方按钮不能退回到含自定义主程序与脚本的普通启动。
  button(root, 'game.common.close').click()
  await vi.waitFor(() => expect(root.querySelector('dialog')).toBeNull())
  // 正文不可访问时仍走启动器自己的工作区，不把原目录当启动参数或建议更新。
  button(root, 'game.import.accessDenied').click()
  const update = await vi.waitFor(() => {
    const action = button(root.querySelector('dialog')!, 'game.import.startLauncher')
    expect(action.disabled).toBe(false)
    return action
  })
  expect(root.textContent).not.toContain(t('game.update.check'))
  expect(root.textContent).not.toContain(t('game.update.publisherHint'))
  update.click()
  expect(launchPublisher).toHaveBeenCalledExactlyOnceWith('atlas', installed.jobId)
  expect(launch).toHaveBeenCalledExactlyOnceWith('atlas')

  // 没有 C: 安装收据时，独立导入冻结的启动器也不能退到本体更新。
  status = installStatus({ imported: { ...importedDirectory, prefixLauncher: true } })
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(root.querySelector('dialog')?.textContent).toContain(t('game.import.ready')))
  expect(button(root.querySelector('dialog')!, 'game.update.openLauncher').disabled).toBe(false)
  expect(root.textContent).not.toContain(t('game.update.check'))
})
