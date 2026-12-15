import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { IpcFailure } from '../../../src/desktop/bridge'
import { useVersionJobsStore } from '../../../src/stores/downloads/versionJobs'
import { accountSite, accountUrl, grantUrl, mountRemoteJobs, openFiles, remoteHost, remoteItem, remoteJob, remoteReady, sites } from './remote'
import { atlas, button, diagnosticId, element, enter, game, gameDirectory, localMods, localReady, localRows, mountMods, notifications, otherGame, sectionTab, select, t, taskId } from './workspace'

const path = '/mods?tab=remote'

test('附件读取错误、无可下载附件与取消都不会发起下载', async () => {
  const host = remoteHost()
  host.remoteMods.details.mockResolvedValueOnce({ error: '附件读取失败', operationId: diagnosticId })
    .mockResolvedValueOnce({ name: 'Unsupported archives', files: [] })
  const { root } = await mountRemoteJobs(host)
  const panel = await remoteReady(root)
  const choose = button(panel, 'mods.remote.chooseFile')
  const dialog = element<HTMLDialogElement>(panel, 'dialog')
  // 读取详情失败走公共反馈，不能先打开空附件窗。
  await vi.waitFor(() => expect(choose.disabled).toBe(false))
  choose.click()
  await vi.waitFor(() => expect(notifications(`附件读取失败 [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(dialog.open).toBe(false)
  // 首次读取失败不能消耗或伪造一条下载作业；检查原始附件查询目标。
  expect(host.remoteMods.details).toHaveBeenLastCalledWith(game.id, 'gamebanana', remoteItem.id)

  // 主目录没有附件信息，只有详情回执才能判断是否存在可用压缩包。
  await openFiles(panel)
  expect(dialog.textContent).toContain(t('mods.remote.noFiles'))
  // 无支持的附件时仍能取消，但不要提供提交入口。
  expect(dialog.querySelector('li button')).toBeNull()
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  button(dialog, 'game.common.cancel').click()
  expect(dialog.open).toBe(false)
  expect(host.downloads.enqueueRemoteMod).not.toHaveBeenCalled()
  // GameBanana 不收 Nexus 许可；两种来源共用附件列表。
  await openFiles(panel)
  expect(dialog.textContent).toContain('Performance.7z')
  expect(dialog.textContent).toContain('Full.zip')
  expect(dialog.querySelector('input')).toBeNull()
  button(element(dialog, 'li:first-child'), 'mods.remote.actionDownload').click()
  await vi.waitFor(() => expect(host.downloads.enqueueRemoteMod).toHaveBeenCalledExactlyOnceWith(game.id, taskId, 'dx11', 'gamebanana', remoteItem.id, 13, remoteItem.name, undefined))
  await vi.waitFor(() => expect(dialog.open).toBe(false))
})

test('资源刷新移除当前来源时关闭旧附件选择', async () => {
  const host = remoteHost()
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  const dialog = await openFiles(panel)
  // 此时选中的附件属于旧来源。换来源之后不能按同一个数字编号提交。
  const replacement = { id: 'replacement-source', name: 'Replacement Source', account: null, grantScheme: null }
  host.remoteMods.sources.mockResolvedValue({ ...sites, providers: [replacement] })
  button(panel, 'mods.actions.refresh').click()
  await vi.waitFor(() => expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, replacement.id, '', 1))
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(host.downloads.enqueueRemoteMod).not.toHaveBeenCalled()
})

test('Nexus 密钥保存与清除只改变附件权限，不重跑目录查询', async () => {
  const host = remoteHost()
  host.remoteMods.credential.mockResolvedValueOnce({ error: '密钥无法保存', operationId: diagnosticId })
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  await select(element<HTMLSelectElement>(panel, 'select'), 'nexus')
  await remoteReady(root)
  // 目录可以匿名读取，附件权限则由当前来源的配置回执决定。
  expect(panel.textContent).toContain(t('mods.remote.credentialHelp'))
  const choose = button(panel, 'mods.remote.chooseFile')
  const save = button(panel, 'mods.remote.credentialSave')
  const token = element<HTMLInputElement>(panel, 'input[type="password"]')
  // 保存、清除和失败的密钥回执都不能让现有目录重新查询。
  const catalogReads = host.remoteMods.catalog.mock.calls.length
  expect(choose.disabled).toBe(true)
  expect(save.disabled).toBe(true)
  await enter(token, '  sample-token  ')
  save.click()
  // 错误也应清空密钥输入，不能把明文留在表单。
  await vi.waitFor(() => expect(notifications('密钥无法保存')).toHaveLength(1))
  expect(host.remoteMods.credential).toHaveBeenLastCalledWith(game.id, 'nexus', 'sample-token')
  expect(token.value).toBe('')
  expect(choose.disabled).toBe(true)

  host.remoteMods.credential.mockResolvedValueOnce({
    error: 'native token refusal', operationId: diagnosticId, errorCode: 'CONFIG_READ_ONLY',
  })
  const sourceReads = host.remoteMods.sources.mock.calls.length
  await enter(token, 'sample-token')
  save.click()
  await vi.waitFor(() => expect(notifications(`${t('configSave.readOnly')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(token.value).toBe('sample-token')
  expect(choose.disabled).toBe(true)
  expect(host.remoteMods.sources).toHaveBeenCalledTimes(sourceReads)

  // 这次没有成功回执；只读账号状态已更新，浏览目录不要随之重载。
  host.remoteMods.credential.mockResolvedValueOnce({
    error: '密钥已发布', operationId: diagnosticId, errorCode: 'CONFIG_PUBLISHED_UNSYNCED',
  })
  host.remoteMods.sources.mockResolvedValueOnce({ ...sites, providers: [sites.providers[0]!, accountSite(true)] })
  save.click()
  await vi.waitFor(() => expect(choose.disabled).toBe(false))
  expect(panel.textContent).toContain(t('mods.remote.credentialConfigured', { source: 'Fixture Mods' }))
  expect(notifications(t('configSave.unsynced'))).toHaveLength(1)
  expect(token.value).toBe('')
  expect(host.remoteMods.credential.mock.calls).toEqual(Array.from({ length: 3 }, () => [game.id, 'nexus', 'sample-token']))
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  element<HTMLAnchorElement>(panel, `a[href="${accountUrl}"]`).click()
  expect(host.openWebLink).toHaveBeenLastCalledWith(accountUrl)
  // 清除密钥不影响目录内容或页码，只收回附件权限。
  button(panel, 'mods.remote.credentialClear').click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.remote.credentialHelp')))
  expect(choose.disabled).toBe(true)
  expect(host.remoteMods.credential).toHaveBeenLastCalledWith(game.id, 'nexus', null)
  expect(host.remoteMods.catalog).toHaveBeenCalledTimes(catalogReads)
})

test('Nexus 许可绑定附件；提交错误在弹窗内提示，后台完成一次并在返回时读盘', async () => {
  const host = remoteHost()
  const enqueue = Promise.withResolvers<IpcFailure>()
  host.remoteMods.sources.mockResolvedValue({ ...sites, providers: [accountSite(true)] })
  host.downloads.enqueueRemoteMod.mockReturnValueOnce(enqueue.promise)
  const { root, pinia, router } = await mountRemoteJobs(host)
  const panel = await remoteReady(root)
  const dialog = await openFiles(panel)
  // 在用户选择具体附件时核对目标，下载不能写入已启用的 Mod 目录。
  expect(dialog.textContent).toContain(gameDirectory + '/Mod/DX11/Mods/.Mods')
  // Happy DOM 将 showModal 表示为 open；补上顶层伪类的选择器行为，不替换通知实现。
  const query = document.querySelector.bind(document)
  vi.spyOn(document, 'querySelector').mockImplementation(selector => query(selector === 'dialog:modal' ? 'dialog[open]' : selector))
  // 授权页链接必须与实际提交的附件属于同一行。
  const fullArchive = element(dialog, 'li:last-child')
  element<HTMLAnchorElement>(fullArchive, `a[href="${grantUrl}"]`).click()
  expect(host.openWebLink).toHaveBeenLastCalledWith(grantUrl)
  const grant = element<HTMLInputElement>(dialog, 'input[type="password"]')
  const uri = 'fixture-permit://arcade/mods/47/files/7?key=sample'
  expect(grant.placeholder).toBe(t('mods.remote.grant', { scheme: 'fixture-permit' }))
  await enter(grant, `  ${uri}  `)
  // 暂缓提交回执，观察忙碌时禁用重复提交与取消。
  const submit = button(fullArchive, 'mods.remote.actionDownload')
  const initialScans = host.modManagement.mods.mock.calls.length
  submit.click()
  await nextTick()
  await vi.waitFor(() => expect(host.downloads.enqueueRemoteMod).toHaveBeenLastCalledWith(game.id, taskId, 'dx11', 'nexus', remoteItem.id, 7, remoteItem.name, uri))
  expect(grant.value).toBe('')
  expect(submit.disabled).toBe(true)
  expect(button(dialog, 'game.common.cancel').disabled).toBe(true)
  expect(dialog.textContent).toContain(t('mods.remote.submitting'))
  // Escape 与取消按钮走不同的原生路径，必须分别受提交状态约束。
  const escape = new Event('cancel', { cancelable: true })
  dialog.dispatchEvent(escape)
  expect(escape.defaultPrevented).toBe(true)

  // 保留附件与选择窗，但清掉已用过的临时许可。
  enqueue.resolve({ error: '许可已失效', operationId: diagnosticId })
  await vi.waitFor(() => expect(notifications(`[诊断 ${diagnosticId}]`, dialog)).toHaveLength(1))
  // 通知附在顶层弹窗内，否则文档中的普通卡片会被原生遮罩盖住。
  expect(dialog.querySelector('[role="alert"]:not(.el-notification)')).toBeNull()
  expect(dialog.open).toBe(true)
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans)
  // 取得作业后可离开附件窗；排队不是成功，既不扫描也不显示导入通知。
  submit.click()
  await vi.waitFor(() => expect(host.downloads.enqueueRemoteMod).toHaveBeenLastCalledWith(game.id, taskId, 'dx11', 'nexus', remoteItem.id, 7, remoteItem.name, undefined))
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans)
  expect(notifications(t('download.remoteMod.imported'))).toHaveLength(0)
  const jobs = useVersionJobsStore(pinia)
  const queued = jobs.active.find(row => row.kind === 'remoteMod' && row.remoteMod?.file === 7)
  expect(queued?.jobId).toBe('47')
  // 复用已受理的活动作业；再次提交只拿回原 ID，不向宿主重发许可或下载请求。
  const duplicate = await jobs.enqueueRemoteMod(game.id, taskId, 'dx11', 'nexus', remoteItem.id, 7, remoteItem.name)
  expect(duplicate?.jobId).toBe(queued?.jobId)
  expect(host.downloads.enqueueRemoteMod).toHaveBeenCalledTimes(2)
  await router.push({ name: 'downloads' })
  await vi.waitFor(() => expect(root.querySelector('.queue #download-47 h3')?.textContent).toContain(remoteItem.name))

  // 离开 Mod 页面后，下载中心仍可收到真实终态；重进工作区重新从磁盘读取。
  host.modManagement.mods.mockResolvedValue([atlas, {
    id: 'lantern', name: remoteItem.name, relativePath: 'Mod/DX11/Mods/.Mods/Lantern.disable', enabled: false,
  }])
  // 宿主的磁盘列表与下载终态独立变化，不把任务名称直接当作本地条目。
  host.history.items.push({ ...host.active.pop()!, phase: 'complete' })
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(notifications(t('download.remoteMod.imported'))).toHaveLength(1))
  // 此时仍在下载中心：完成提示不依赖 Mod 组件存活，也不会触发后台页面读盘。
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans)
  await router.push({ name: 'mods' })
  await vi.waitFor(() => expect(root.querySelector('.local-mods')).not.toBeNull())
  expect(localRows(await localReady(root))).toContain(remoteItem.name)
  expect(element(root, '[data-tone="disabled"] .stat-value').textContent).toBe('2')
  expect(notifications(t('download.remoteMod.imported'))).toHaveLength(1)
})

test('当前工作区只在同一游戏和安装任务真正完成时刷新', async () => {
  const host = remoteHost()
  const target = { game: game.id, task: taskId, workspace: 'dx11', provider: 'gamebanana', item: 47, file: 13 } as const
  const oldInstall = remoteJob('45', 'Old Arcade install', { ...target, task: '12' })
  const otherInstall = remoteJob('46', 'Harbor install', { ...target, game: otherGame.id })
  const failed = remoteJob('47', 'Failed Arcade Mod', { ...target, item: 48 })
  const matching = remoteJob('48', remoteItem.name, target)
  const otherWorkspace = remoteJob('43', 'DX12', { ...target, workspace: 'dx12' })
  // 旧宿主只发出版本标识。即使其前缀恰好命中当前目录，也不能推测刷新目标。
  const missing = { ...matching, jobId: '44', name: 'Legacy target', releaseId: `${game.id}:${taskId}:dx11:gamebanana:47:13`, remoteMod: undefined }
  const ignored = [oldInstall, otherInstall, otherWorkspace, missing]
  host.active.push(...ignored, failed, matching)
  const { root, pinia } = await mountRemoteJobs(host)
  const jobs = useVersionJobsStore(pinia)
  await remoteReady(root)
  await vi.waitFor(() => expect(jobs.active).toHaveLength(6))
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenCalledWith(game.id, taskId, { kind: 'list' }, 'dx11'))
  const initialScans = host.modManagement.mods.mock.calls.length

  // 等这些终态先结算，避免与真正匹配的完成事件合并到同一次刷新。
  host.active.splice(0, 5)
  host.history.items.push(...ignored.map(row => ({ ...row, phase: 'complete' } as const)), { ...failed, phase: 'failed' })
  await jobs.refresh()
  await vi.waitFor(() => expect(jobs.history).toHaveLength(5))
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans)

  sectionTab(root, 'local').click()
  await vi.waitFor(() => expect(root.querySelector('.local-mods')).not.toBeNull())
  const panel = await localReady(root)
  const localWrite = Promise.withResolvers<typeof localMods>()
  host.modManagement.mods.mockReturnValueOnce(localWrite.promise)
  button(panel, 'mods.local.importArchive').click()
  host.modManagement.mods.mockResolvedValue([...localMods, {
    id: 'lantern', name: remoteItem.name, relativePath: 'Mod/DX11/Mods/.Mods/Lantern.disable', enabled: false,
  }])
  host.history.items.push({ ...host.active.pop()!, phase: 'complete' })
  await jobs.refresh()
  // 正在写入的本地操作有独立回执；不能用提前发出的扫描覆盖或漏掉它。
  await vi.waitFor(() => expect(jobs.history).toHaveLength(6))
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans + 1)
  localWrite.resolve(localMods)
  await vi.waitFor(() => expect(localRows(panel)).toContain(remoteItem.name))
  // 重复读取同一历史快照不得重复扫描或重发成功通知。
  await jobs.refresh()
  expect(host.modManagement.mods).toHaveBeenCalledTimes(initialScans + 2)
  expect(notifications(t('download.remoteMod.imported')).filter(node => node.textContent?.includes(remoteItem.name))).toHaveLength(1)
})

test('发布冲突在下载通知和历史中显示失败，不触发导入成功', async () => {
  const host = remoteHost()
  const pending = remoteJob('49', remoteItem.name, { game: game.id, task: taskId, workspace: 'dx11', provider: 'gamebanana', item: 47, file: 13 })
  host.active.push(pending)
  const { root, pinia, router } = await mountRemoteJobs(host)
  const jobs = useVersionJobsStore(pinia)
  await vi.waitFor(() => expect(jobs.active[0]?.jobId).toBe(pending.jobId))
  await router.push({ name: 'downloads' })
  await vi.waitFor(() => expect(jobs.loading).toBe(false))
  host.active.pop()
  host.history.items.push({ ...pending, phase: 'failed', error: 'MOD_WORKSPACE_BODY_CONFLICT' })
  await jobs.refresh()
  const explanation = t('download.remoteMod.bodyConflict')
  const row = await vi.waitFor(() => element(root, '#download-49[data-outcome="error"]'))
  const details = element(row, 'details')
  element(details, 'summary').click()
  expect(details.textContent).toContain(explanation)
  expect(details.textContent).toContain(t('download.job.reference', { id: '49' }))
  expect(details.textContent).not.toContain('MOD_WORKSPACE_BODY_CONFLICT')
  expect(notifications(explanation)).toHaveLength(1)
  expect(notifications(t('download.remoteMod.imported'))).toHaveLength(0)
})

test('选好附件后其他窗口撤销分配，确认下载不得把旧附件加入队列', async () => {
  const host = remoteHost()
  const { root } = await mountRemoteJobs(host)
  const panel = await remoteReady(root)
  const dialog = await openFiles(panel)
  host.gameProfiles.read.mockResolvedValue({ value: null })
  button(element(dialog, 'li:first-child'), 'mods.remote.actionDownload').click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.workspace.unassigned')))
  expect(dialog.open).toBe(false)
  expect(button(panel, 'mods.remote.chooseFile').disabled).toBe(true)
  expect(host.downloads.enqueueRemoteMod).not.toHaveBeenCalled()
  expect(host.gameProfiles.patch).not.toHaveBeenCalled()
})
