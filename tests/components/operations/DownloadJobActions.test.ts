import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import type { DownloadJob, GameDownloadJob, InstallerDetails, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'
import { downloadsHost, job } from './downloads'

const parentId = '9223372036854775781'

test('暂停、继续和取消都等待宿主回执，取消确认不会跨阶段保留', async () => {
  const queued: DownloadJob = { ...job(parentId, 'Pending runtime', 'queued'), actions: ['pause', 'cancel'] }
  const active: DownloadJob[] = [queued]
  const { bridge, history } = downloadsHost(active)
  // 将三个写操作的回执分离，验证每种在途状态，而不是假设点击即成功。
  const pause = Promise.withResolvers<ProtonReply<DownloadJob>>()
  const resume = Promise.withResolvers<ProtonReply<DownloadJob>>()
  const cancel = Promise.withResolvers<ProtonReply<DownloadJob>>()
  bridge.pause.mockReturnValue(pause.promise)
  bridge.resume.mockReturnValue(resume.promise)
  bridge.cancel.mockReturnValue(cancel.promise)
  const { root } = await mountSurface(App, { path: '/downloads', globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  const selector = `#download-${parentId}`
  const row = await vi.waitFor(() => {
    expect(root.querySelector(selector)).not.toBeNull()
    return root.querySelector(selector)!
  })

  // 在用户尚未确认时，宿主可以先暂停；旧阶段下的取消框必须关闭。
  button(row, '取消').click()
  const dialog = row.querySelector('dialog')!
  expect(dialog.open).toBe(true)
  // 窗口恢复焦点重新查询宿主，不通过测试直接替换账本状态。
  active[0] = { ...queued, phase: 'paused', actions: ['resume', 'cancel'] }
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  // 关闭旧对话框不等于发送取消，任务仍在暂停队列里。
  expect(bridge.cancel).not.toHaveBeenCalled()

  // 继续操作占用同一父号，仍可见的按钮都不能再次提交。
  button(row, '继续').click()
  await nextTick()
  expect(button(row, '继续').disabled).toBe(true)
  expect(button(row, '取消').disabled).toBe(true)
  expect(bridge.resume).toHaveBeenCalledExactlyOnceWith(parentId)
  active[0] = queued
  resume.resolve({ value: queued })
  await vi.waitFor(() => expect(button(row, '暂停').disabled).toBe(false))

  // 暂停冲突不能乐观地改成已暂停；操作错误仍保留宿主诊断编号。
  button(row, '暂停').click()
  await nextTick()
  expect(button(row, '暂停').disabled).toBe(true)
  expect(bridge.pause).toHaveBeenCalledExactlyOnceWith(parentId)
  pause.resolve({ error: 'host refused to pause', operationId: 'a-2-1' })
  await vi.waitFor(() => expect(notice('[诊断 a-2-1]')).toBeDefined())
  expect(button(row, '暂停').disabled).toBe(false)

  // 原生表单的保留按钮只关闭对话框；再次打开才可明确取消。
  button(row, '取消').click()
  button(dialog, '保留任务').click()
  expect(dialog.open).toBe(false)
  expect(bridge.cancel).not.toHaveBeenCalled()
  button(row, '取消').click()
  button(dialog, '确认取消').click()
  expect(dialog.open).toBe(false)
  expect(bridge.cancel).toHaveBeenCalledExactlyOnceWith(parentId)
  // 点击确认后还未收到回执，任务在原队列中保持禁用。
  await nextTick()
  expect(button(row, '取消').disabled).toBe(true)
  // 终态列表才负责展示历史，命令回执不能让活动行留在队列。
  const cancelled = { ...queued, phase: 'cancelled' } as const
  active.length = 0
  history.items = [cancelled]
  cancel.resolve({ value: cancelled })
  await vi.waitFor(() => expect(root.querySelector(`.history ${selector}`)?.textContent).toContain('已取消'))
  expect(root.querySelector(`.queue ${selector}`)).toBeNull()
  // 即使旧终态回执意外保留活动操作，历史行也不提供按钮。
  expect(root.querySelector(`.history ${selector} button`)).toBeNull()
})

test('安装器审批属于父任务，用户稍后处理后轮询不会再打开', async () => {
  const waiting: GameDownloadJob = { ...job(parentId, 'Fixture game', 'awaiting_installer'), kind: 'game', gameId: 'game-fixture',
    actions: ['reviewInstaller', 'cancel'] }
  const details: InstallerDetails = { jobId: parentId, gameId: waiting.gameId, source: 'Fixture publisher',
    setup: '/media/setup.exe', sha256: 'ca'.repeat(32), gameDir: '/games/fixture', prefix: '/prefix/fixture',
    windowsDir: 'Z:\\games\\fixture', runtimes: [], unavailable: null }
  const { bridge } = downloadsHost([waiting])
  bridge.installerDetails.mockResolvedValue({ value: details })
  const { root } = await mountSurface(App, { path: `/downloads?job=${parentId}`,
    globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(document.activeElement?.id).toBe(`download-${parentId}`))
  expect(root.querySelector('#installer-title')).toBeNull()

  // 外部深链接只聚焦任务；查看审批是独立的用户动作，不等于执行向导。
  button(root, '查看安装器').click()
  await nextTick()
  // 对话框由查看操作挂载，并非预先藏在任务行中。
  const dialog = root.querySelector<HTMLDialogElement>('dialog[aria-labelledby="installer-title"]')!
  expect(dialog.open).toBe(true)
  await vi.waitFor(() => expect(dialog.textContent).toContain(details.setup))
  expect(bridge.installerDetails).toHaveBeenCalledExactlyOnceWith(parentId)
  // 宿主未给出可用运行时；打开详情不能使运行按钮获得授权。
  expect(button(dialog, '运行安装器').disabled).toBe(true)
  button(dialog, '稍后处理').click()
  await vi.waitFor(() => expect(root.querySelector('#installer-title')).toBeNull())
  // 再观察一次真实列表读取；用户关闭这一动作应跨宿主重读保留。
  const reads = bridge.list.mock.calls.length
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(bridge.list.mock.calls.length).toBeGreaterThan(reads))
  expect(root.querySelector('#installer-title')).toBeNull()
  expect(button(root, '查看安装器').disabled).toBe(false)
})

test('同阶段只展示宿主实际下发的操作，缺省的旧快照保持只读', async () => {
  const legacy = job('1', 'Legacy transfer', 'queued')
  const active: DownloadJob[] = [legacy, { ...legacy, jobId: '2', actions: ['cancel'] }]
  const { bridge } = downloadsHost(active)
  const { root } = await mountSurface(App, { path: '/downloads', globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(root.querySelector('#download-2 .actions button')?.textContent).toBe('取消'))
  expect(root.querySelector('#download-1')).not.toBeNull()
  expect(root.querySelector('#download-1 button')).toBeNull()

  // 确认前收回取消操作，既不能发出命令，也不应继续保留模态框。
  button(root.querySelector('#download-2')!, '取消').click()
  active[1] = { ...legacy, jobId: '2', actions: ['pause'] }
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(root.querySelector('#download-2 .actions button')?.textContent).toBe('暂停'))
  expect(root.querySelector('#download-2 dialog')).toBeNull()
  expect(bridge.cancel).not.toHaveBeenCalled()
})
