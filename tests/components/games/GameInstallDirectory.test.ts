import { expect, test, vi } from 'vitest'
import type { GameInstallStatus } from '../../../src/desktop/bridge'
import { mountInstall } from './installSurface'
import { button, enter, field, importedDirectory, installed, installStatus, notice, t } from './fixtures'

test('原生入口可不带后缀，模式不符时保留草稿并提示先保存运行模式', async () => {
  const entry = 'Linux 目录/Game'
  const body = { ...importedDirectory, entry }
  let status = installStatus({ importChannels: [body.channel] })
  const pick = vi.fn().mockResolvedValue({ status: 'selected', path: body.root })
  const bind = vi.fn().mockResolvedValueOnce({ error: 'runtime mismatch', errorCode: 'GAME_IMPORT_RUNTIME_MISMATCH' })
    .mockImplementationOnce(async () => {
      status = installStatus({ imported: body })
      return { value: { ok: true } }
    })
  const { root } = await mountInstall({ gameStatus: async () => ({ value: status }), bindGameDirectory: bind }, pick)
  const choose = await vi.waitFor(() => button(root, 'game.import.chooseFolder'))
  choose.click()
  const submit = await vi.waitFor(() => button(root, 'game.import.bind'))
  expect(submit.form?.textContent).toContain(t('game.import.runtimeHint'))
  await enter(field(submit.form!, 'game.import.entry'), entry)
  submit.click()
  await notice(t('game.import.runtimeMismatchHint'))
  // 保存操作独立于目录登记，界面不发送可伪造的模式字段。
  await vi.waitFor(() => expect(submit.disabled).toBe(false))
  submit.click()
  await vi.waitFor(() => expect(root.textContent).toContain(entry))
  expect(bind).toHaveBeenNthCalledWith(2, 'atlas', body.root, body.channel, entry)
})

test('先选本体目录和明确渠道，自动入口不可用时保留草稿并允许相对路径', async () => {
  // 已有目录的渠道由用户确认；发行版默认值只属于下载流程。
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
  // 此处刷新必须重新读宿主，不能继续显示过期的 Windows 路径。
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
  // 无论入口是否缺失，更正都应在原任务上发生，不发布新绑定。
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

// 权限和未知故障不是入口不存在，也不能继续使用已打开的更正草稿。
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
