import { expect, test, vi } from 'vitest'
import { h } from 'vue'
import GameInstallSettings from '../../../src/components/games/install/GameInstallSettings.vue'
import { useGameInstallStatus } from '../../../src/composables/games/useGameInstallStatus'
import type { GameInstallStatus, GameMaintenance, GamePathKind, GamePathReply, ProtonReply } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, enter, field, importedDirectory, installed, installStatus, notice, t } from './fixtures'

function mountInstall(downloads?: Record<string, unknown>, chooseGamePath?: (kind: GamePathKind) => Promise<GamePathReply>) {
  // 保持安装页和真实父级一致：刷新只查询宿主，不把命令受理当成安装快照。
  return mountSurface({ setup() {
    const { status, reading, readError, refresh } = useGameInstallStatus(() => 'atlas')
    return () => h(GameInstallSettings, { gameId: 'atlas', gameName: 'Atlas', status: status.value,
      reading: reading.value, readError: readError.value, refresh })
  } }, { globals: { ssmt4Desktop: downloads && { downloads, chooseGamePath } } })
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

test('网页预览无法登记本机目录，也不会显示桌面文件选择器', async () => {
  const { root } = await mountInstall()
  // 网页没有原生目录权限，不能把浏览器草稿当作宿主登记。
  await notice(t('game.install.desktopOnly'))
  expect(root.textContent).not.toContain(t('game.import.chooseFolder'))
})

test('先选本体目录和明确渠道，自动入口不可用时保留草稿并允许相对路径', async () => {
  const release = { channel: 'global', quality: 'high', version: '9.8.7' }
  let status = installStatus({
    importChannels: ['global', 'regional'],
    options: { folder: 'Atlas', revision: 'r1', releases: [release], default: release },
  })
  const gameStatus = async () => ({ value: status })
  const pick = vi.fn().mockResolvedValueOnce({ status: 'selected', path: '/external/Old Atlas' })
    .mockResolvedValueOnce({ status: 'selected', path: importedDirectory.root })
  const bind = vi.fn().mockResolvedValueOnce({ error: 'missing entry', errorCode: 'GAME_IMPORT_ENTRY_REQUIRED' })
    .mockImplementationOnce(async () => {
      status = { ...status, imported: importedDirectory }
      return { value: { ok: true } }
    })
  const { root } = await mountInstall({ gameStatus, bindGameDirectory: bind }, pick)
  // 文件选择尚未完成时不能提前填写入口，更不能拿 EXE 的父目录猜本体根。
  const choose = await vi.waitFor(() => button(root, 'game.import.chooseFolder'))
  expect(root.querySelector('[aria-describedby$="-entry-hint"]')).toBeNull()
  choose.click()
  const submit = await vi.waitFor(() => button(root, 'game.import.bind'))
  expect(pick).toHaveBeenCalledExactlyOnceWith('directory')
  // 下载默认发行版不能推测已有游戏属于哪个渠道。
  expect(submit.disabled).toBe(true)
  await enter(field(submit.form!, 'game.release.channel'), 'global')
  // 首次导入可以重选，选择器本身不提交任何绑定。
  button(root, 'game.import.reselectFolder').click()
  await vi.waitFor(() => expect(submit.form?.textContent).toContain(importedDirectory.root))
  expect(bind).not.toHaveBeenCalled()
  submit.click()
  await notice(t('game.import.entryRequired'))
  expect(bind).toHaveBeenNthCalledWith(1, 'atlas', importedDirectory.root, 'global', '')
  // 宿主拒绝自动入口后，重试沿用用户确认的根和渠道，只补相对路径。
  await enter(field(submit.form!, 'game.import.entry'), importedDirectory.entry)
  await vi.waitFor(() => expect(submit.disabled).toBe(false))
  submit.click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.import.ready')))
  expect(bind).toHaveBeenNthCalledWith(2, 'atlas', importedDirectory.root, 'global', importedDirectory.entry)
  // 屏蔽的是首装计划及其版本；应继续展示映射工作区供用户定位。
  expect(root.textContent).toContain(importedDirectory.gameDir)
  expect(root.textContent).not.toContain(release.version)
  expect(root.textContent).not.toContain(t('game.install.chooseRelease'))
  expect(root.textContent).not.toContain(t('game.maintenance.uninstall'))
})

test.each(['', importedDirectory.entry])('关联 C: 启动器可选本体入口，离线解除不会伪装成卸载（%j）', async (entry) => {
  const launcher = { ...installed, entryInPrefix: true } as const
  // 关联沿用已有启动器任务号；正文和启动器的可用性是两个独立状态。
  const body = { ...importedDirectory, jobId: launcher.jobId, associated: true, entry,
    windowsPath: 'C:\\Games\\Atlas' } as const
  let status = installStatus({ installed: launcher })
  const pick = vi.fn().mockResolvedValue({ status: 'selected', path: body.root })
  const bind = vi.fn(async () => {
    status = installStatus({ installed: launcher, imported: body })
    return { value: { ok: true } }
  })
  const forget = vi.fn(async () => {
    status = installStatus({ installed: launcher })
    return { value: { ok: true } }
  })
  const { root } = await mountInstall({ gameStatus: async () => ({ value: status }),
    bindGameDirectory: bind, forgetGameDirectory: forget }, pick)
  const choose = await vi.waitFor(() => button(root, 'game.import.chooseFolder'))
  choose.click()
  const associate = await vi.waitFor(() => button(root, 'game.import.associate'))
  // C: 渠道取自收据；留空只关联目录，不会猜测主程序。
  expect(associate.form?.querySelector('select')).toBeNull()
  expect(associate.form?.textContent).toContain(t('game.import.associateEntryHint'))
  await enter(field(associate.form!, 'game.import.entry'), entry)
  associate.click()
  await vi.waitFor(() => expect(root.textContent).toContain(body.windowsPath))
  expect(bind).toHaveBeenCalledExactlyOnceWith('atlas', body.root, launcher.channel, entry)
  if (entry) expect(root.textContent).toContain(entry)
  expect(root.textContent).toContain(t('game.import.windowsHint'))
  expect(root.textContent).toContain(t('game.import.launcherReady'))
  expect(root.textContent).not.toContain(launcher.version)
  expect([...root.querySelectorAll('button')].map(el => el.textContent?.trim())).not.toContain(t('game.maintenance.verify'))

  // 断盘不会丢掉关联。不能显示宿主未提供的 Windows 路径，也不能跳过解除确认。
  status = installStatus({ installed: launcher, imported: { ...body, state: 'offline', windowsPath: null } })
  button(root, 'game.install.refreshStatus').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.import.offline')))
  expect(root.textContent).not.toContain(t('game.import.windowsPath'))
  const unlink = button(root, 'game.import.forget')
  unlink.click()
  await vi.waitFor(() => expect(document.activeElement).toBe(button(root, 'game.common.cancel')))
  expect(root.textContent).toContain(t('game.import.forgetWarning'))
  button(root, 'game.common.cancel').click()
  expect(forget).not.toHaveBeenCalled()
  const unlinkAgain = await vi.waitFor(() => button(root, 'game.import.forget'))
  // 已取消的确认不能授权随后操作，必须再次明确请求解除。
  unlinkAgain.click()
  const confirm = await vi.waitFor(() => button(root, 'game.import.confirmForget'))
  confirm.click()
  await vi.waitFor(() => expect(root.textContent).not.toContain(body.root))
  expect(forget).toHaveBeenCalledExactlyOnceWith('atlas', launcher.jobId)
  expect(root.textContent).toContain(t('game.import.launcherReady'))
})

test.each([
  { state: 'missingEntry', associated: false, oldEntry: importedDirectory.entry },
  { state: 'ready', associated: false, oldEntry: importedDirectory.entry },
  { state: 'ready', associated: true, oldEntry: '' },
  { state: 'ready', associated: true, oldEntry: 'Wrong/Binary.exe' },
] as const)('原地更正入口，不解除原登记或工作区（$state / $associated / $oldEntry）', async ({ state, associated, oldEntry }) => {
  const launcher = associated ? { ...installed, entryInPrefix: true as const } : null
  const original = { ...importedDirectory, associated, entry: oldEntry,
    jobId: launcher?.jobId ?? importedDirectory.jobId, prefix: launcher?.prefix ?? importedDirectory.prefix }
  let status = installStatus({ installed: launcher, imported: { ...original, state } })
  const entry = 'Another/Game.exe'
  const failure = '测试：所选主程序无效'
  // 第一次只拒绝入口，第二次才更新登记；两次都不能移除原绑定。
  const forget = vi.fn()
  const bind = vi.fn().mockResolvedValueOnce({ error: failure }).mockImplementationOnce(async () => {
    status = { ...status, imported: { ...original, entry } }
    return { value: { ok: true } }
  })
  // 即使当前资源不提供渠道选项，更正也只使用原任务的已冻结渠道。
  const pick = vi.fn()
  const { root } = await mountInstall({ gameStatus: async () => ({ value: status }),
    bindGameDirectory: bind, forgetGameDirectory: forget }, pick)
  const correct = await vi.waitFor(() => button(root, 'game.import.correctEntry'))
  const relink = t(associated ? 'game.import.relinkAssociated' : 'game.import.relink')
  if (state === 'ready') expect(root.textContent).toContain(relink)
  else {
    expect(root.textContent).toContain(t('game.import.missingEntryHint'))
    expect(root.textContent).not.toContain(relink)
  }
  correct.click()
  const path = await vi.waitFor(() => field<HTMLInputElement>(root, 'game.import.entry'))
  const save = button(root, 'game.import.saveEntry')
  expect(save.form?.textContent).not.toContain(t('game.import.reselectFolder'))
  await enter(path, 'Invalid/Game.exe')
  save.click()
  await notice(failure)
  // 错误入口不改变从宿主读取的旧入口，也不能把错误当成成功并关闭草稿。
  if (original.entry) expect(root.textContent).toContain(original.entry)
  expect(path.value).toBe('Invalid/Game.exe')
  expect(forget).not.toHaveBeenCalled()

  // 修改入口不打开选目录对话框，也不先拆除用户原有的挂载点。
  await enter(path, entry)
  await vi.waitFor(() => expect(save.disabled).toBe(false))
  save.click()
  await vi.waitFor(() => expect(root.textContent).toContain(entry))
  expect(root.textContent).toContain(original.prefix)
  expect(bind.mock.calls).toEqual([
    ['atlas', original.root, original.channel, 'Invalid/Game.exe'],
    ['atlas', original.root, original.channel, entry],
  ])
  expect(forget).not.toHaveBeenCalled()
  expect(pick).not.toHaveBeenCalled()
})

test.each(['accessDenied', 'unknown'] as const)('外部绑定状态 %s 废弃旧入口草稿，恢复访问后保留原登记', async state => {
  const choice = { channel: importedDirectory.channel, quality: 'high', version: '9.8.7' }
  const options = { folder: 'Atlas', revision: 'r1', releases: [choice], default: choice }
  let imported: NonNullable<GameInstallStatus['imported']> = importedDirectory
  const bind = vi.fn(), forget = vi.fn(), check = vi.fn()
  const { root } = await mountInstall({ gameStatus: async () => ({ value: installStatus({ imported, options }) }),
    bindGameDirectory: bind, forgetGameDirectory: forget, checkGameDirectoryUpdate: check })
  const correct = await vi.waitFor(() => button(root, 'game.import.correctEntry'))
  correct.click()
  await vi.waitFor(() => button(root, 'game.import.saveEntry'))
  await enter(field(root, 'game.import.entry'), 'Other/Game.exe')
  expect(button(root, 'game.import.saveEntry').disabled).toBe(false)

  // 暂时无法核验根目录不是取消登记：只关闭依赖旧证据的写入表单。
  imported = { ...imported, state }
  button(root, 'game.install.refreshStatus').click()
  const hint = t(`game.import.${state}Hint`)
  await vi.waitFor(() => expect(root.querySelector('.alert-error')?.textContent).toContain(hint))
  for (const key of ['correctEntry', 'saveEntry', 'relink', 'missingEntry', 'offline']) {
    expect(root.textContent).not.toContain(t(`game.import.${key}`))
  }
  expect(root.textContent).not.toContain(t('game.update.check'))
  expect(root.textContent).toContain(imported.root)
  expect(root.textContent).toContain(imported.prefix)
  button(root, 'game.import.forget').click()
  await vi.waitFor(() => button(root, 'game.import.confirmForget'))
  button(root, 'game.common.cancel').click()

  // 恢复后重开的更正框使用宿主原入口，而不是故障前的未保存文字。
  imported = importedDirectory
  button(root, 'game.install.refreshStatus').click()
  await vi.waitFor(() => expect(button(root, 'game.update.check').disabled).toBe(false))
  button(root, 'game.import.correctEntry').click()
  await vi.waitFor(() => expect(field<HTMLInputElement>(root, 'game.import.entry').value).toBe(imported.entry))
  expect(button(root, 'game.import.saveEntry').disabled).toBe(true)
  expect(bind).not.toHaveBeenCalled()
  expect(forget).not.toHaveBeenCalled()
  expect(check).not.toHaveBeenCalled()
})
